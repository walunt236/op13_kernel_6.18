use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::ebpf::EbpfRec;
use crate::sys::{dev_major, dev_minor, epoch_sec, now_ms};

pub const MODDIR: &str = "/data/adb/chaos";
pub const PROF_DIR: &str = "/data/adb/chaos/io_profiles";
pub const LOGFILE: &str = "/data/adb/chaos/io_prefetch.log";
pub const PAGE_BYTES: u64 = 4096;
pub const MAX_PREFETCH_BYTES: u64 = 64 << 20;
pub const MERGE_GAP: u64 = 16384;
pub const LEARN_MAX_PROFILES: usize = 128;
pub const LEARN_MIN_BYTES: u64 = 1 << 20;
pub const LEARN_MIN_EXTENTS: usize = 5;
pub const LEARN_DURATION_MS: u64 = 4000;
pub const SCAN_INTERVAL_MS: u64 = 250;

#[derive(Clone, Copy)]
pub struct Ev {
    pub tid: i32,
    pub maj: u32,
    pub min: u32,
    pub ino: u64,
    pub ofs: u64,
    pub order: u32,
    pub t_ms: u64,
}

#[derive(Clone, Copy)]
pub struct Ext {
    pub off: u64,
    pub len: u64,
    pub first_t: u64,
}

pub struct FileRec {
    pub path: String,
    pub extents: Vec<Ext>,
    pub first_t: u64,
    pub bytes: u64,
}

#[derive(Clone)]
pub struct Pext {
    pub off: u64,
    pub len: u64,
    pub hits: u32,
    pub first_t: u64,
    pub path: String,
}

#[derive(Default)]
pub struct Profile {
    pub extents: Vec<Pext>,
    pub runs: i32,
    pub updated: u64,
}

#[derive(Default)]
pub struct ScanState {
    pub pmap: HashMap<(u32, u32, u64), String>,
    pub tids: HashSet<i32>,
}

impl ScanState {
    pub fn clear(&mut self) {
        self.pmap.clear();
        self.pmap.shrink_to_fit();
        self.tids.clear();
        self.tids.shrink_to_fit();
    }

    pub fn pm_put(&mut self, maj: u32, min: u32, ino: u64, path: &str) {
        self.pmap.entry((maj, min, ino)).or_insert_with(|| path.to_owned());
    }

    pub fn pm_get(&self, maj: u32, min: u32, ino: u64) -> Option<&str> {
        self.pmap.get(&(maj, min, ino)).map(String::as_str)
    }

    pub fn ts_add(&mut self, tid: i32) {
        if tid > 0 {
            self.tids.insert(tid);
        }
    }

    pub fn ts_has(&self, tid: i32) -> bool {
        tid > 0 && self.tids.contains(&tid)
    }

    pub fn scan_pid_paths(&mut self, pid: i32) {
        if let Ok(f) = File::open(format!("/proc/{pid}/maps")) {
            let reader = BufReader::new(f);
            for line in reader.lines().map_while(Result::ok) {
                self.parse_maps_line(&line);
            }
        }
        if let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) {
            for ent in entries.flatten() {
                let name = ent.file_name();
                let nb = name.as_encoded_bytes();
                if nb.is_empty() || !nb[0].is_ascii_digit() {
                    continue;
                }
                let lp = ent.path();
                let Ok(target) = fs::read_link(&lp) else { continue };
                let Some(rp) = target.to_str() else { continue };
                if !path_ok(rp) {
                    continue;
                }
                let Ok(meta) = fs::metadata(&lp) else { continue };
                if !meta.is_file() {
                    continue;
                }
                let dev = meta.dev();
                self.pm_put(dev_major(dev), dev_minor(dev), meta.ino(), rp);
            }
        }
    }

    fn parse_maps_line(&mut self, line: &str) {
        let mut it = line.split_whitespace();
        let (_range, _perms, _off, Some(dev_s), Some(ino_s)) =
            (it.next(), it.next(), it.next(), it.next(), it.next())
        else {
            return;
        };
        let Some((maj_s, min_s)) = dev_s.split_once(':') else { return };
        let (Ok(maj), Ok(min), Ok(ino)) = (
            u32::from_str_radix(maj_s, 16),
            u32::from_str_radix(min_s, 16),
            ino_s.parse::<u64>(),
        ) else {
            return;
        };
        // Find path after inode column, preserving spaces inside path
        let Some(pos) = line.find(ino_s) else { return };
        let rest = line[pos + ino_s.len()..].trim_start_matches([' ', '\t']);
        let path = rest.trim_end_matches(['\r', '\n']);
        if !path_ok(path) {
            return;
        }
        self.pm_put(maj, min, ino, path);
    }

    pub fn scan_pkg(&mut self, pkg: &str, nproc: &mut i32, er: Option<&EbpfRec>) {
        let Ok(entries) = fs::read_dir("/proc") else { return };
        for ent in entries.flatten() {
            let name = ent.file_name();
            let Some(ns) = name.to_str() else { continue };
            let b = ns.as_bytes();
            if b.is_empty() || !matches!(b[0], b'1'..=b'9') {
                continue;
            }
            let Ok(pid) = ns.parse::<i32>() else { continue };
            let Ok(cb) = fs::read(format!("/proc/{pid}/cmdline")) else { continue };
            if cb.is_empty() {
                continue;
            }
            let end = cb.iter().position(|&c| c == 0).unwrap_or(cb.len());
            let Ok(argv0) = std::str::from_utf8(&cb[..end]) else { continue };
            if argv0 != pkg && !argv0.starts_with(pkg) {
                continue;
            }
            if argv0.len() > pkg.len() && argv0.as_bytes()[pkg.len()] != b':' {
                continue;
            }
            *nproc += 1;
            self.ts_add(pid);
            if let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) {
                for tent in tasks.flatten() {
                    if let Some(ts) = tent.file_name().to_str() {
                        if let Ok(tid) = ts.parse::<i32>() {
                            self.ts_add(tid);
                        }
                    }
                }
            }
            self.scan_pid_paths(pid);
            if let Some(rec) = er {
                let _ = rec.watch(pid as u32, 0);
            }
        }
    }
}

pub fn path_ok(p: &str) -> bool {
    if !p.starts_with('/') {
        return false;
    }
    if p.contains(" (deleted)") || p.contains("anon_inode") || p.contains("memfd:") {
        return false;
    }
    if p.contains("/dev/") || p.contains("/proc/") || p.contains("/sys/") {
        return false;
    }
    true
}

#[derive(Default)]
pub struct PsiState {
    pub mem10: f64,
    pub io10: f64,
    pub avail_mb: i64,
    pub mem_ok: bool,
    pub io_ok: bool,
    pub avail_ok: bool,
}

fn parse_psi_avg10(path: &str) -> Option<f64> {
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let Some(some) = line.find("some ") else { continue };
        let rest = &line[some..];
        let Some(pos) = rest.find("avg10=") else { continue };
        let val_s = rest[pos + 6..].split_whitespace().next()?;
        if let Ok(v) = val_s.parse::<f64>() {
            return Some(v);
        }
    }
    None
}

fn parse_memavail_mb() -> Option<i64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemAvailable:") {
            if let Some(num) = rest.split_whitespace().next() {
                if let Ok(kb) = num.parse::<i64>() {
                    return Some(kb / 1024);
                }
            }
        }
    }
    None
}

pub fn read_psi_state() -> (PsiState, bool) {
    let mut ps = PsiState::default();
    if let Some(v) = parse_psi_avg10("/proc/pressure/memory") {
        ps.mem10 = v;
        ps.mem_ok = true;
    }
    if let Some(v) = parse_psi_avg10("/proc/pressure/io") {
        ps.io10 = v;
        ps.io_ok = true;
    }
    if let Some(v) = parse_memavail_mb() {
        ps.avail_mb = v;
        ps.avail_ok = true;
    }
    let ok = ps.mem_ok && ps.io_ok && ps.avail_ok;
    (ps, ok)
}

pub fn prof_exists(dir: &str, proc_name: &str) -> Option<String> {
    let p = format!("{dir}/{proc_name}.prof");
    if Path::new(&p).is_file() {
        return Some(proc_name.to_owned());
    }
    if let Some((base, _)) = proc_name.split_once(':') {
        let bp = format!("{dir}/{base}.prof");
        if Path::new(&bp).is_file() {
            return Some(base.to_owned());
        }
    }
    None
}

pub fn count_profiles(dir: &str) -> usize {
    let Ok(rd) = fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.len() > 5 && n.ends_with(".prof")))
        .count()
}

pub fn profile_meta(path: &str) -> Option<(i32, u64)> {
    let f = File::open(path).ok()?;
    let mut line = String::new();
    let mut reader = BufReader::new(f);
    let _ = reader.read_line(&mut line);
    let mut runs = 1;
    let mut updated = 0u64;
    if line.contains("# iopref_v2") {
        if let Some(pos) = line.find("runs=") {
            if let Some(tok) = line[pos + 5..].split_whitespace().next() {
                if let Ok(r) = tok.parse::<i32>() {
                    runs = r;
                }
            }
        }
        if let Some(pos) = line.find("updated=") {
            if let Some(tok) = line[pos + 8..].split_whitespace().next() {
                if let Ok(u) = tok.parse::<u64>() {
                    updated = u;
                }
            }
        }
    }
    if runs < 1 {
        runs = 1;
    }
    Some((runs, updated))
}

pub fn prof_load_file(path: &str) -> io::Result<Profile> {
    let f = File::open(path)?;
    let reader = BufReader::new(f);
    let mut p = Profile { extents: Vec::new(), runs: 1, updated: 0 };
    let mut seq = 0u64;

    for line in reader.lines().map_while(Result::ok) {
        if line.starts_with('#') {
            if let Some(pos) = line.find("runs=") {
                if let Some(tok) = line[pos + 5..].split_whitespace().next() {
                    if let Ok(r) = tok.parse::<i32>() {
                        p.runs = r;
                    }
                }
            }
            if let Some(pos) = line.find("updated=") {
                if let Some(tok) = line[pos + 8..].split_whitespace().next() {
                    if let Ok(u) = tok.parse::<u64>() {
                        p.updated = u;
                    }
                }
            }
            if p.runs < 1 {
                p.runs = 1;
            }
            continue;
        }
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        let Some((off_s, rest)) = split_first_ws(s) else { continue };
        let Ok(off) = off_s.parse::<u64>() else { continue };
        let Some((len_s, rest)) = split_first_ws(rest) else { continue };
        let Ok(len) = len_s.parse::<u64>() else { continue };

        let mut hits = 1u32;
        let path_s = if rest.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            if let Some((h_s, after_h)) = split_first_ws(rest) {
                if let Ok(hv) = h_s.parse::<u64>() {
                    hits = hv.min(u32::MAX as u64) as u32;
                    after_h
                } else {
                    rest
                }
            } else {
                rest
            }
        } else {
            rest
        };
        if !path_s.starts_with('/') {
            continue;
        }
        p.extents.push(Pext {
            off,
            len,
            hits: hits.max(1),
            first_t: seq,
            path: path_s.to_owned(),
        });
        seq += 1;
    }
    Ok(p)
}

fn split_first_ws(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start_matches([' ', '\t']);
    let idx = s.find([' ', '\t'])?;
    let first = &s[..idx];
    let rest = s[idx..].trim_start_matches([' ', '\t']);
    Some((first, rest))
}

pub fn prof_write_atomic(pdir: &str, pkg: &str, p: &mut Profile) -> io::Result<(u64, usize)> {
    let path = format!("{pdir}/{pkg}.prof");
    let tmp = format!("{pdir}/.{pkg}.prof.tmp.{}", std::process::id());

    p.extents.sort_by(|a, b| {
        b.hits
            .cmp(&a.hits)
            .then_with(|| a.first_t.cmp(&b.first_t))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.off.cmp(&b.off))
    });

    let mut total = 0u64;
    let mut count = 0usize;
    let write_res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new().write(true).create(true).truncate(true).open(&tmp)?;
        writeln!(f, "# iopref_v2 runs={} updated={}", p.runs, p.updated)?;
        for e in &p.extents {
            if total.saturating_add(e.len) > MAX_PREFETCH_BYTES {
                continue;
            }
            writeln!(f, "{} {} {} {}", e.off, e.len, e.hits, e.path)?;
            total += e.len;
            count += 1;
        }
        f.flush()?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok((total, count))
}

pub fn prof_evict_lru(dir: &str, exclude_pkg: &str) -> Option<Result<String, (String, io::Error)>> {
    let rd = fs::read_dir(dir).ok()?;
    let mut best: Option<(i64, String, std::path::PathBuf)> = None;
    for ent in rd.flatten() {
        let fname = ent.file_name();
        let Some(ns) = fname.to_str() else { continue };
        let Some(pkg) = ns.strip_suffix(".prof") else { continue };
        if pkg.is_empty() || pkg == exclude_pkg {
            continue;
        }
        let path = ent.path();
        let Ok(meta) = fs::metadata(&path) else { continue };
        let mtime = meta.mtime();
        let replace = match &best {
            None => true,
            Some((bm, bp, _)) => mtime < *bm || (mtime == *bm && pkg < bp.as_str()),
        };
        if replace {
            best = Some((mtime, pkg.to_owned(), path));
        }
    }
    let (_, pkg, path) = best?;
    match fs::remove_file(&path) {
        Ok(()) => Some(Ok(pkg)),
        Err(e) => Some(Err((pkg, e))),
    }
}

pub fn prof_merge_overlaps(p: &mut Profile) {
    p.extents.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.off.cmp(&b.off))
            .then_with(|| a.len.cmp(&b.len))
    });
    let mut merged: Vec<Pext> = Vec::with_capacity(p.extents.len());
    for cur in p.extents.drain(..) {
        if let Some(prev) = merged.last_mut() {
            if prev.path == cur.path
                && cur.off <= prev.off.saturating_add(prev.len).saturating_add(MERGE_GAP)
            {
                let pend = prev.off.saturating_add(prev.len);
                let cend = cur.off.saturating_add(cur.len);
                if cend > pend {
                    prev.len = cend - prev.off;
                }
                prev.hits = prev.hits.max(cur.hits);
                prev.first_t = prev.first_t.min(cur.first_t);
                continue;
            }
        }
        merged.push(cur);
    }
    let max_hits = p.runs.max(1) as u32;
    for e in &mut merged {
        e.hits = e.hits.clamp(1, max_hits);
    }
    p.extents = merged;
}

pub fn prof_fuse(old: &mut Profile, np: &Profile) {
    for n in &np.extents {
        let mut matched = false;
        let ns = n.off;
        let ne = ns.saturating_add(n.len);
        for o in &mut old.extents {
            if o.path != n.path {
                continue;
            }
            let os = o.off;
            let oe = os.saturating_add(o.len);
            if os < ne && ns < oe {
                matched = true;
                o.hits = o.hits.saturating_add(n.hits.max(1));
                let s = os.min(ns);
                let e = oe.max(ne);
                o.off = s;
                o.len = e - s;
                o.first_t = o.first_t.min(n.first_t);
            }
        }
        if !matched {
            old.extents.push(Pext {
                off: n.off,
                len: n.len,
                hits: n.hits.max(1),
                first_t: n.first_t,
                path: n.path.clone(),
            });
        }
    }
    old.runs += 1;
    old.updated = epoch_sec();
    prof_merge_overlaps(old);
    if old.runs >= 3 {
        let keep_bytes: u64 = old.extents.iter().filter(|e| e.hits > 1).map(|e| e.len).sum();
        if keep_bytes >= LEARN_MIN_BYTES {
            old.extents.retain(|e| e.hits > 1);
        }
    }
}

pub fn profile_finalize(
    pdir: &str,
    pkg: &str,
    mut np: Profile,
    log_fn: &dyn Fn(&str),
) -> io::Result<i32> {
    let _ = fs::create_dir_all(MODDIR);
    let _ = fs::create_dir_all(pdir);
    let path = format!("{pdir}/{pkg}.prof");
    let existed = Path::new(&path).exists();

    let mut final_prof = if existed {
        match prof_load_file(&path) {
            Ok(mut old) if !old.extents.is_empty() && old.runs < 4 => {
                prof_fuse(&mut old, &np);
                old
            }
            _ => {
                np.runs = 1;
                np.updated = epoch_sec();
                np
            }
        }
    } else {
        np.runs = 1;
        np.updated = epoch_sec();
        np
    };

    if !existed {
        for _ in 0..LEARN_MAX_PROFILES {
            if count_profiles(pdir) < LEARN_MAX_PROFILES {
                break;
            }
            match prof_evict_lru(pdir, pkg) {
                Some(Ok(evicted)) => log_fn(&format!("lru evicted pkg={evicted}")),
                Some(Err((evicted, err))) => {
                    log_fn(&format!("lru evict failed pkg={evicted}: {err}"));
                    break;
                }
                None => break,
            }
        }
    }

    let runs = final_prof.runs;
    prof_write_atomic(pdir, pkg, &mut final_prof)?;
    Ok(runs)
}

pub struct RecSummary {
    pub files: Vec<FileRec>,
    pub kept: usize,
    pub extents: usize,
    pub total: u64,
    pub total_bytes: u64,
}

pub fn build_rec_fs(evs: &[Ev], scan: &ScanState) -> RecSummary {
    let mut keep: Vec<Ev> = evs
        .iter()
        .copied()
        .filter(|e| {
            scan.ts_has(e.tid)
                && scan.pm_get(e.maj, e.min, e.ino).is_some_and(path_ok)
        })
        .collect();
    let kept = keep.len();

    keep.sort_by(|a, b| {
        a.maj
            .cmp(&b.maj)
            .then_with(|| a.min.cmp(&b.min))
            .then_with(|| a.ino.cmp(&b.ino))
            .then_with(|| a.ofs.cmp(&b.ofs))
    });

    let mut path_idx: HashMap<String, usize> = HashMap::new();
    let mut files: Vec<FileRec> = Vec::new();
    let mut i = 0;
    while i < keep.len() {
        let mut j = i;
        while j < keep.len()
            && keep[j].maj == keep[i].maj
            && keep[j].min == keep[i].min
            && keep[j].ino == keep[i].ino
        {
            j += 1;
        }
        if let Some(path) = scan.pm_get(keep[i].maj, keep[i].min, keep[i].ino) {
            let idx = if let Some(&idx) = path_idx.get(path) {
                idx
            } else {
                let idx = files.len();
                path_idx.insert(path.to_owned(), idx);
                files.push(FileRec {
                    path: path.to_owned(),
                    extents: Vec::new(),
                    first_t: u64::MAX,
                    bytes: 0,
                });
                idx
            };
            let f = &mut files[idx];
            for ev in &keep[i..j] {
                f.first_t = f.first_t.min(ev.t_ms);
                let len = PAGE_BYTES << ev.order.min(20);
                f.extents.push(Ext { off: ev.ofs, len, first_t: ev.t_ms });
            }
        }
        i = j;
    }

    for f in &mut files {
        f.extents.sort_by_key(|e| e.off);
        let mut merged: Vec<Ext> = Vec::with_capacity(f.extents.len());
        for ext in f.extents.drain(..) {
            if let Some(prev) = merged.last_mut() {
                if ext.off <= prev.off.saturating_add(prev.len).saturating_add(MERGE_GAP) {
                    let pend = prev.off.saturating_add(prev.len);
                    let nend = ext.off.saturating_add(ext.len);
                    if nend > pend {
                        prev.len = nend - prev.off;
                    }
                    prev.first_t = prev.first_t.min(ext.first_t);
                    continue;
                }
            }
            merged.push(ext);
        }
        f.bytes = merged.iter().map(|e| e.len).sum();
        f.extents = merged;
    }

    files.sort_by_key(|f| f.first_t);

    let mut extents = 0usize;
    let mut total = 0u64;
    let mut total_bytes = 0u64;
    for f in &files {
        for e in &f.extents {
            if total.saturating_add(e.len) > MAX_PREFETCH_BYTES {
                continue;
            }
            total += e.len;
            extents += 1;
        }
        total_bytes += f.bytes;
    }

    RecSummary { files, kept, extents, total, total_bytes }
}

pub fn rec_fs_to_prof(files: &[FileRec]) -> Profile {
    let mut p = Profile { extents: Vec::new(), runs: 1, updated: epoch_sec() };
    let mut written = 0u64;
    for f in files {
        for e in &f.extents {
            if written.saturating_add(e.len) > MAX_PREFETCH_BYTES {
                continue;
            }
            p.extents.push(Pext {
                off: e.off,
                len: e.len,
                hits: 1,
                first_t: e.first_t,
                path: f.path.clone(),
            });
            written += e.len;
        }
    }
    p
}

pub fn parse_tracefs_event(line: &str) -> Option<Ev> {
    let tag = concat!("mm_filemap_add_to_page_cache", ":");
    let pos = line.find(tag)?;
    let rest = &line[pos + tag.len()..];

    let mut maj = None;
    let mut min = None;
    let mut ino = None;
    let mut ofs = None;
    let mut order = None;
    let mut it = rest.split_whitespace();
    while let Some(tok) = it.next() {
        if tok == "dev" {
            if let Some(d) = it.next() {
                if let Some((a, b)) = d.split_once(':') {
                    maj = a.parse::<u32>().ok();
                    min = b.parse::<u32>().ok();
                }
            }
        } else if tok == "ino" {
            if let Some(v) = it.next() {
                ino = u64::from_str_radix(v.trim_start_matches("0x"), 16).ok();
            }
        } else if let Some(v) = tok.strip_prefix("ofs=") {
            ofs = v.parse::<u64>().ok();
        } else if let Some(v) = tok.strip_prefix("order=") {
            order = v.parse::<u32>().ok();
        }
    }

    let br = line.find(" [")?;
    let prefix = &line[..br];
    let dash = prefix.rfind('-')?;
    let tid: i32 = prefix[dash + 1..].trim().parse().ok()?;
    if tid <= 0 {
        return None;
    }

    Some(Ev {
        tid,
        maj: maj?,
        min: min?,
        ino: ino?,
        ofs: ofs?,
        order: order?,
        t_ms: now_ms(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_v1_v2_load_and_fusion() {
        let dir = format!("/tmp/iopref_test_{}", std::process::id());
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // v1 profile compatibility
        let v1_path = format!("{dir}/com.test.app.prof");
        fs::write(&v1_path, "0 65536 /data/app/base.apk\n131072 1048576 /data/app/oat/base.odex\n").unwrap();
        let p1 = prof_load_file(&v1_path).unwrap();
        assert_eq!(p1.runs, 1);
        assert_eq!(p1.extents.len(), 2);
        assert_eq!(p1.extents[0].hits, 1);

        // Fuse run 2 & run 3 -> noise (hits=1) pruned when remaining >= 1 MiB
        let mut fused = p1;
        let run2 = Profile {
            runs: 1,
            updated: 100,
            extents: vec![
                Pext { off: 131072, len: 1048576, hits: 1, first_t: 1, path: "/data/app/oat/base.odex".into() },
                Pext { off: 0, len: 8192, hits: 1, first_t: 2, path: "/data/app/noise.bin".into() },
            ],
        };
        prof_fuse(&mut fused, &run2);
        assert_eq!(fused.runs, 2);

        let run3 = Profile {
            runs: 1,
            updated: 200,
            extents: vec![
                Pext { off: 131072, len: 1048576, hits: 1, first_t: 1, path: "/data/app/oat/base.odex".into() },
            ],
        };
        prof_fuse(&mut fused, &run3);
        assert_eq!(fused.runs, 3);
        assert_eq!(fused.extents.len(), 1);
        assert_eq!(fused.extents[0].hits, 3);
        assert_eq!(fused.extents[0].path, "/data/app/oat/base.odex");

        let (bytes, count) = prof_write_atomic(&dir, "com.test.app", &mut fused).unwrap();
        assert_eq!(bytes, 1048576);
        assert_eq!(count, 1);

        let reloaded = prof_load_file(&v1_path).unwrap();
        assert_eq!(reloaded.runs, 3);
        assert_eq!(reloaded.extents[0].hits, 3);
        assert_eq!(profile_meta(&v1_path).unwrap().0, 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_parse_tracefs_and_build_rec() {
        let line = "   main-12345 [002] ..... 123.456: mm_filemap_add_to_page_cache: dev 253:10 ino 1a2b pfn=0x100 ofs=4096 order=2";
        let ev = parse_tracefs_event(line).unwrap();
        assert_eq!(ev.tid, 12345);
        assert_eq!(ev.maj, 253);
        assert_eq!(ev.min, 10);
        assert_eq!(ev.ino, 0x1a2b);
        assert_eq!(ev.ofs, 4096);
        assert_eq!(ev.order, 2);

        let mut scan = ScanState::default();
        scan.ts_add(12345);
        scan.pm_put(253, 10, 0x1a2b, "/data/app/test.apk");
        let sum = build_rec_fs(&[ev], &scan);
        assert_eq!(sum.kept, 1);
        assert_eq!(sum.extents, 1);
        assert_eq!(sum.total, 16384);
    }
}

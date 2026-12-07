use anyhow::{Context, Result, bail};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::parse::Comment;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct Replacement {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// The replacement that swaps a comment's source bytes for its reflowed text,
/// or "None" when the reflow produced nothing or reproduced the original.
pub fn make_replacement(c: &Comment, rewritten: String, source: &str) -> Option<Replacement> {
    let original = &source[c.start_byte..c.end_byte];
    if rewritten.is_empty() {
        return None;
    }
    let mut text = rewritten;
    if original.ends_with('\r') && !text.ends_with('\r') {
        // Some line-comment nodes (shell, C++ "//", Rust docs) hold the "\r" of
        // a CRLF ending, though never the "\n". Re-append it so the span's "\r"
        // plus the out-of-span "\n" still form a CRLF separator, rather than
        // collapsing to a lone LF.
        text.push('\r');
    }
    if text == original {
        return None;
    }
    Some(Replacement {
        start: c.start_byte,
        end: c.end_byte,
        text,
    })
}

pub fn validate(reps: &[Replacement], source: &str, comments: &[Comment]) -> Result<()> {
    // Sort by (start, end) so a zero-width insertion at "x" orders before any
    // range that also starts at "x". Without the "end" tiebreaker the overlap
    // check below would read a boundary insert as an overlap (the range would
    // set "last_end = y > x", then the insert at "x" trips "x < last_end"). A
    // manual-page relocation never places its insert at another replacement's
    // start, but ordering the check correctly kills the latent fragility.
    let sorted = sorted_replacements(reps);
    let mut last_end = 0usize;

    // Both slices are sorted by start offset, so the containment search below
    // advances a cursor instead of rescanning "comments" from zero for every
    // replacement. That scan was O(replacements x comments); on a 2 MB file
    // with 16k changed comments it was most of the run time.
    let mut cursor = 0usize;
    for r in &sorted {
        if r.start < last_end {
            bail!("replacement ranges overlap at byte {}", r.start);
        }
        if r.start > r.end {
            bail!("replacement range inverted at byte {}", r.start);
        }
        if r.end > source.len() {
            bail!("replacement range past end of source");
        }

        // UTF-8 boundary safety: replace_range panics on a non-char-boundary
        // offset. A malformed range from earlier in the pipeline would crash
        // the process. Fail fast with a clear error.
        if !source.is_char_boundary(r.start) || !source.is_char_boundary(r.end) {
            bail!(
                "replacement [{}..{}] not on UTF-8 char boundaries",
                r.start,
                r.end
            );
        }

        // A zero-width insertion writes new bytes into a code region, the one
        // exception to "never touch non-comment bytes". Authorize it only at a
        // recorded relocation target: a comment's "relocate_before"
        // (manual-page hoist) or "param_shift" (drifted parameter comment). A
        // stray offset from the plan layer can't splice text into arbitrary
        // code. Empty-text zero-width spans are no-ops and always fine.
        if r.start == r.end {
            if !r.text.is_empty()
                && !comments.iter().any(|c| {
                    c.relocate_before == Some(r.start)
                        || c.param_shift.map(|s| s.insert_at) == Some(r.start)
                })
            {
                bail!(
                    "zero-width insertion at {} is not an authorized relocation target",
                    r.start
                );
            }
            last_end = r.end;
            continue;
        }

        // Comments are disjoint and sorted, so the first one ending past
        // "r.start" is the only possible container.
        while cursor < comments.len() && comments[cursor].end_byte <= r.start {
            cursor += 1;
        }
        let rest = &comments[cursor..];
        let contained = rest
            .first()
            .is_some_and(|c| r.start >= c.start_byte && r.end <= c.end_byte);
        if !contained {
            // Group span: a replacement covering several comment ranges plus
            // the whitespace between them. Walk the gaps directly instead of
            // painting a coverage bitmap: every byte not inside a comment must
            // be whitespace.
            let mut gap_start = r.start;
            for c in rest {
                if c.start_byte >= r.end {
                    break;
                }
                check_whitespace_gap(source, gap_start, c.start_byte.min(r.end), r)?;
                gap_start = gap_start.max(c.end_byte).min(r.end);
            }
            check_whitespace_gap(source, gap_start, r.end, r)?;
        }
        last_end = r.end;
    }
    Ok(())
}

/// Every byte in "[start, end)" must be whitespace: it lies inside a
/// replacement range but outside every comment, so rewriting it is only
/// authorized when it is the gap between two comments in a group.
fn check_whitespace_gap(source: &str, start: usize, end: usize, r: &Replacement) -> Result<()> {
    if start >= end {
        return Ok(());
    }
    let bytes = source.as_bytes();
    for (offset, &byte) in bytes[start..end].iter().enumerate() {
        if !byte.is_ascii_whitespace() {
            bail!(
                "replacement [{}..{}] covers non-comment non-whitespace byte at {}",
                r.start,
                r.end,
                start + offset
            );
        }
    }
    Ok(())
}

pub fn apply(source: &str, reps: &[Replacement]) -> String {
    // Build the result in one forward pass. The old form spliced end-to-start
    // with "replace_range", which memmoved the tail once per replacement; on a
    // file with thousands of changed comments that is quadratic for no reason.
    //
    // Sort by (start, end) ascending, the same total order "validate" uses, so
    // that when a zero-width insert shares a start with a range, the insert is
    // emitted first and lands just before the range, deterministically rather
    // than depending on "reps" order.
    let sorted = sorted_replacements(reps);
    let grown: usize = sorted.iter().map(|r| r.text.len()).sum();
    let mut out = String::with_capacity(source.len() + grown);
    let mut cut = 0usize;
    for r in &sorted {
        // "validate" rejects overlaps, so "r.start >= cut" always holds; the
        // clamp only keeps an unvalidated caller from panicking on a slice.
        out.push_str(&source[cut..r.start.max(cut)]);
        out.push_str(&r.text);
        cut = r.end.max(cut);
    }
    out.push_str(&source[cut.min(source.len())..]);
    out
}

fn sorted_replacements(reps: &[Replacement]) -> Vec<&Replacement> {
    let mut sorted: Vec<&Replacement> = reps.iter().collect();
    sorted.sort_by_key(|r| (r.start, r.end));
    sorted
}

pub fn write_atomic(path: &Path, content: &str) -> Result<()> {
    // Symlink safety: rename() onto a symlink replaces the symlink with a
    // regular file, leaving the real target unchanged. Resolve to the canonical
    // target first so we always rewrite the file the caller expects.
    let target: PathBuf = fs::canonicalize(path)
        .with_context(|| format!("canonicalize write target: {}", path.display()))?;
    let parent = target.parent().unwrap_or(Path::new("."));
    let original = fs::metadata(&target)
        .with_context(|| format!("stat write target: {}", target.display()))?;
    refuse_unrewritable(&original)?;

    let tmp_path = parent.join(temp_name(&target));
    {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);

        // Born owner-only. The temp file holds a full copy of the source, and
        // until ownership and the ACL have been carried over, any group or
        // other bit could apply to the wrong people. The exact mode is set once
        // those are in place.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp_path)
            .with_context(|| format!("create temp file: {}", tmp_path.display()))?;

        // From here on the temp file exists, so every failure path has to
        // remove it. Leaking ".foo.h.commentflow.1234.0.567.tmp" into the
        // user's source tree on a full disk is not an acceptable way to fail.
        let filled = fill_temp(&mut f, &tmp_path, content, &target, &original);
        if let Err(e) = filled {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
    }

    if let Err(e) = fs::rename(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e).with_context(|| format!("rename onto: {}", target.display()));
    }
    // Fsync the parent directory so the rename survives a crash.
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Write the content, carry the original's metadata over, and sync.
fn fill_temp(
    f: &mut fs::File,
    tmp_path: &Path,
    content: &str,
    target: &Path,
    original: &fs::Metadata,
) -> Result<()> {
    f.write_all(content.as_bytes())
        .with_context(|| format!("write temp file: {}", tmp_path.display()))?;
    carry_metadata(target, original, f)?;
    f.sync_all()
        .with_context(|| format!("sync temp file: {}", tmp_path.display()))
}

/// The cases where replacing the file by rename would do something other than
/// "edit this file", checked before anything is created.
fn refuse_unrewritable(original: &fs::Metadata) -> Result<()> {
    // A rename needs only a writable directory, so without this the write bits
    // on the file would protect nothing.
    if original.permissions().readonly() {
        bail!("refusing to rewrite a read-only file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if original.nlink() > 1 {
            bail!(
                "refusing to rewrite a file with {} hard links: the rewrite would detach it from the others",
                original.nlink()
            );
        }
    }
    Ok(())
}

/// Unique temp name: pid + monotonic counter + nanos. Avoids the race where two
/// concurrent runs on the same file truncate each other's temp file. The source
/// name is only there to identify a stray, so it is cut short: using it whole
/// would push a long name past NAME_MAX.
fn temp_name(target: &Path) -> String {
    let file_name = target.file_name().and_then(|n| n.to_str()).unwrap_or("out");
    let mut end = file_name.len().min(64);
    while !file_name.is_char_boundary(end) {
        end -= 1;
    }
    let stem = &file_name[..end];
    let pid = process::id();
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!(".{stem}.commentflow.{pid}.{seq}.{nanos}.tmp")
}

/// Give the temp file the original's ownership, extended attributes, and mode.
/// An error means the replacement would not be guarded the way the original is,
/// so the caller must not rename it into place.
fn carry_metadata(target: &Path, original: &fs::Metadata, tmp: &fs::File) -> Result<()> {
    #[cfg(unix)]
    {
        let source = fs::File::open(target)
            .with_context(|| format!("open for metadata: {}", target.display()))?;
        carry_ownership(target, original, &source, tmp)?;
        carry_xattrs(&source, tmp)?;
    }
    #[cfg(not(unix))]
    let _ = target;

    // Mode goes last: write and chown clear setuid/setgid, and setting an ACL
    // rewrites the group bits. Judged by the result, not by what chmod says:
    // some filesystems (exFAT, FAT32, SMB mounts) reject it while the mode
    // already matches, and success can still drop a bit.
    let chmod = tmp.set_permissions(original.permissions());
    if tmp.metadata().context("stat temp file")?.permissions() != original.permissions() {
        chmod.context("cannot preserve the file's mode")?;
        bail!("cannot preserve the file's mode");
    }
    Ok(())
}

#[cfg(unix)]
const ACCESS_ACL: &str = "system.posix_acl_access";

/// An unprivileged process cannot always give a file away. That is tolerable
/// only where keeping our own ids grants nobody anything new.
#[cfg(unix)]
fn carry_ownership(
    target: &Path,
    original: &fs::Metadata,
    source: &fs::File,
    tmp: &fs::File,
) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, fchown};

    let created = tmp.metadata().context("stat temp file")?;
    let mode = original.mode();
    if created.gid() != original.gid()
        && let Err(e) = fchown(tmp, None, Some(original.gid()))
    {
        // The group bits, setgid, and an ACL's owning-group entry would all
        // pass to a different group.
        let harmless = mode & 0o2000 == 0
            && (mode >> 3) & 7 == mode & 7
            && read_xattr(source, ACCESS_ACL)?.is_none();
        if !harmless {
            return Err(e).context("cannot preserve the file's group");
        }
    }
    if created.uid() != original.uid()
        && let Err(e) = fchown(tmp, Some(original.uid()), None)
    {
        // We become the owner. Acceptable for a file we could have edited in
        // place anyway (a shared group-writable tree), and for no other.
        let harmless =
            mode & 0o4000 == 0 && fs::OpenOptions::new().write(true).open(target).is_ok();
        if !harmless {
            return Err(e).context("cannot preserve the file's owner");
        }
    }
    Ok(())
}

/// "None" both for an absent attribute and for a filesystem without any.
#[cfg(unix)]
fn read_xattr(file: &fs::File, name: &str) -> Result<Option<Vec<u8>>> {
    use xattr::FileExt;
    match file.get_xattr(name) {
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => Ok(None),
        other => other.with_context(|| format!("read extended attribute {name}")),
    }
}

#[cfg(unix)]
fn carry_xattrs(source: &fs::File, tmp: &fs::File) -> Result<()> {
    use xattr::FileExt;

    let names: Vec<_> = match source.list_xattr() {
        Ok(names) => names.collect(),
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => return Ok(()),
        Err(e) => return Err(e).context("list extended attributes"),
    };

    // A default ACL on the directory gives the temp file entries the original
    // never had, and the chmod that follows would unmask them.
    if !names.iter().any(|n| n == ACCESS_ACL) && read_xattr(tmp, ACCESS_ACL)?.is_some() {
        tmp.remove_xattr(ACCESS_ACL)
            .context("cannot remove the inherited ACL")?;
    }

    for name in &names {
        // Integrity signatures describe the old content; the kernel owns them.
        if name == "security.ima" || name == "security.evm" {
            continue;
        }
        let copied = source.get_xattr(name).and_then(|value| match value {
            // Skip an identical value: a security label the kernel already
            // assigned may not be settable again.
            Some(v) if tmp.get_xattr(name).ok().flatten().as_ref() != Some(&v) => {
                tmp.set_xattr(name, &v)
            }
            _ => Ok(()),
        });

        // "system." and "security." carry access control and must survive. The
        // rest is annotation, some of it (macOS "com.apple.*") not ours to set.
        let shown = name.to_string_lossy();
        if (shown.starts_with("system.") || shown.starts_with("security."))
            && let Err(e) = copied
        {
            return Err(e).with_context(|| format!("cannot preserve extended attribute {shown}"));
        }
    }
    Ok(())
}

// Integration tests for the stdin ("-") filter mode and "--files-from". All
// drive the real binary, so argument parsing, "Args::validate", and the stdin
// plumbing are exercised end to end rather than through the parser alone.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_commentflow")
}

fn fresh_tmp(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("commentflow-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the binary with the given args, feeding "input" on stdin. Returns
/// (exit code, stdout, stderr).
fn run(args: &[&str], input: &[u8]) -> (Option<i32>, String, String) {
    let mut child = Command::new(bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");

    // A run that rejects its arguments exits before it ever reads stdin, so
    // this write races that exit and loses whenever the child wins: EPIPE. That
    // is the binary behaving correctly, and the assertions that follow are
    // about the exit code and stderr, which wait_with_output still collects.
    // Only a real I/O failure is worth failing a test over.
    let mut stdin = child.stdin.take().unwrap();
    if let Err(e) = stdin.write_all(input)
        && e.kind() != std::io::ErrorKind::BrokenPipe
    {
        panic!("write to child stdin: {e}");
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

const LONG: &str =
    "comment that is plainly long enough to wrap when the column limit is forced down to forty";

#[test]
fn stdin_filter_reflows_each_language() {
    let cases = [
        ("c", format!("// {LONG}\nint x = 0;\n")),
        ("cpp", format!("// {LONG}\nint x = 0;\n")),
        ("rust", format!("// {LONG}\nfn f() {{}}\n")),
        ("shell", format!("# {LONG}\nx=0\n")),
    ];
    for (lang, src) in cases {
        let (code, stdout, stderr) = run(
            &["-", "--lang", lang, "--column-limit", "40"],
            src.as_bytes(),
        );
        assert_eq!(code, Some(0), "{lang}: exit 0; stderr={stderr}");
        assert!(
            stdout.lines().count() > src.lines().count(),
            "{lang}: comment must wrap, got:\n{stdout}"
        );
        // Out-of-comment code line survives verbatim.
        let code_line = src.lines().last().unwrap();
        assert!(
            stdout.contains(code_line),
            "{lang}: code line must be untouched, got:\n{stdout}"
        );
    }
}

#[test]
fn stdin_check_exits_1_and_writes_nothing() {
    let src = format!("// {LONG}\nint x = 0;\n");
    let (code, stdout, _) = run(
        &["--check", "-", "--lang", "c", "--column-limit", "40"],
        src.as_bytes(),
    );
    assert_eq!(code, Some(1), "would-change must exit 1");
    assert!(stdout.is_empty(), "--check must not emit the source");
}

#[test]
fn stdin_diff_uses_stdin_label() {
    let src = format!("// {LONG}\nint x = 0;\n");
    let (code, stdout, _) = run(
        &["--diff", "-", "--lang", "c", "--column-limit", "40"],
        src.as_bytes(),
    );
    assert_eq!(code, Some(0));
    assert!(stdout.contains("<stdin>"), "diff header must label <stdin>");
}

#[test]
fn stdin_without_lang_errors() {
    let (code, _, stderr) = run(&["-"], b"// hi\n");
    assert_eq!(code, Some(2), "missing --lang must exit 2");
    assert!(stderr.contains("--lang"), "error must mention --lang");
}

#[test]
fn stdin_mixed_with_paths_errors() {
    // foo.c need not exist: validation fires before any file is opened.
    let (code, _, stderr) = run(&["-", "foo.c", "--lang", "c"], b"// hi\n");
    assert_eq!(code, Some(2), "a '-' mixed with paths must exit 2");
    assert!(stderr.contains('-'), "error must reference the '-' source");
}

#[test]
fn files_from_file_backed_reflows_in_place() {
    let tmp = fresh_tmp("ff-file");
    let a = tmp.join("a.c");
    let b = tmp.join("b.rs");
    let orig = format!("// {LONG}\nint x = 0;\n");
    std::fs::write(&a, &orig).unwrap();
    std::fs::write(&b, format!("// {LONG}\nfn f() {{}}\n")).unwrap();
    let list = tmp.join("list.txt");
    // Blank line in the middle must be skipped.
    std::fs::write(&list, format!("{}\n\n{}\n", a.display(), b.display())).unwrap();

    let (code, _, stderr) = run(
        &[
            "--files-from",
            list.to_str().unwrap(),
            "--column-limit",
            "40",
        ],
        b"",
    );
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert!(
        std::fs::read_to_string(&a).unwrap().lines().count() > orig.lines().count(),
        "a.c must be reflowed in place"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn files_from_nul_delimited_and_stdin() {
    let tmp = fresh_tmp("ff-nul");
    let a = tmp.join("a.c");
    let orig = format!("// {LONG}\nint x = 0;\n");
    std::fs::write(&a, &orig).unwrap();
    // NUL-delimited list fed on stdin via "--files-from -".
    let list = format!("{}\0", a.display());
    let (code, _, stderr) = run(
        &["--files-from", "-", "--column-limit", "40"],
        list.as_bytes(),
    );
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert!(
        std::fs::read_to_string(&a).unwrap().lines().count() > orig.lines().count(),
        "a.c must be reflowed via NUL stdin list"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

// Unix only because the fixture cannot exist elsewhere: Win32 rejects '\n' in a
// filename outright (ERROR_INVALID_NAME), so there is no such path to feed the
// list reader. The reader itself is platform-independent; this is the only
// platform that can hold the input that proves it.
#[cfg(unix)]
#[test]
fn files_from_nul_path_with_embedded_newline() {
    // A NUL-delimited list must NOT also split on '\n': a path containing a
    // newline (legal on Unix, exactly why -print0 exists) stays one entry.
    let tmp = fresh_tmp("ff-nul-nl");
    let weird = tmp.join("a\nb.c");
    let orig = format!("// {LONG}\nint x = 0;\n");
    std::fs::write(&weird, &orig).unwrap();
    let list = format!("{}\0", weird.display());
    let (code, _, stderr) = run(
        &["--files-from", "-", "--column-limit", "40"],
        list.as_bytes(),
    );
    assert_eq!(
        code,
        Some(0),
        "embedded-newline path must resolve; stderr={stderr}"
    );
    assert!(
        std::fs::read_to_string(&weird).unwrap().lines().count() > orig.lines().count(),
        "the embedded-newline path must be reflowed, not shredded into two"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn files_from_empty_list_exits_0() {
    let (code, _, _) = run(&["--files-from", "-"], b"\n\n");
    assert_eq!(code, Some(0), "empty list is success");
}

#[test]
fn files_from_unreadable_list_exits_2() {
    let (code, _, _) = run(&["--files-from", "/no/such/list/file/here.txt"], b"");
    assert_eq!(code, Some(2), "unreadable list must exit 2");
}

#[test]
fn no_input_source_errors() {
    let (code, _, _) = run(&["--column-limit", "40"], b"");
    assert_eq!(code, Some(2), "no input source must error");
}

#[test]
fn stdin_filter_byte_faithful_unchanged() {
    // 1. LF, short, no trailing newline
    let src1 = "// short\nfn f() {}";
    let (code1, stdout1, _) = run(
        &["-", "--lang", "rust", "--column-limit", "80"],
        src1.as_bytes(),
    );
    assert_eq!(code1, Some(0));
    assert_eq!(stdout1, src1);

    // 2. CRLF, short, with trailing CRLF
    let src2 = "// short\r\nfn f() {}\r\n";
    let (code2, stdout2, _) = run(
        &["-", "--lang", "rust", "--column-limit", "80"],
        src2.as_bytes(),
    );
    assert_eq!(code2, Some(0));
    assert_eq!(stdout2, src2);
}

#[test]
fn stdin_filter_byte_faithful_changed() {
    // Check that reflowing a long comment preserves the exact file-ending
    // format
    let src = format!("// {LONG}");
    let (code, stdout, _) = run(
        &["-", "--lang", "rust", "--column-limit", "40"],
        src.as_bytes(),
    );
    assert_eq!(code, Some(0));
    assert!(!stdout.ends_with('\n'));
    assert!(!stdout.ends_with('\r'));
    assert!(stdout.contains("\n// "));
}

#[test]
fn files_from_list_contains_dash_errors() {
    let (code, _, stderr) = run(&["--files-from", "-"], b"-\n");
    assert_eq!(code, Some(2));
    assert!(stderr.contains('-') || stderr.contains("extension"));
}

#[test]
fn dir_reflows_supported_skips_unsupported() {
    let tmp = fresh_tmp("dir-mixed");
    let wrap = format!("// {LONG}\nint x = 0;\n");
    std::fs::write(tmp.join("a.c"), &wrap).unwrap();
    std::fs::write(tmp.join("b.rs"), format!("// {LONG}\nfn f() {{}}\n")).unwrap();
    // Unsupported extensions are silently skipped, not errors.
    std::fs::write(tmp.join("notes.txt"), &wrap).unwrap();
    std::fs::write(tmp.join("README.md"), &wrap).unwrap();

    let (code, _, stderr) = run(&[tmp.to_str().unwrap(), "--column-limit", "40"], b"");
    assert_eq!(
        code,
        Some(0),
        "unsupported files must not error; stderr={stderr}"
    );
    assert!(
        std::fs::read_to_string(tmp.join("a.c"))
            .unwrap()
            .lines()
            .count()
            > wrap.lines().count(),
        "a.c must be reflowed"
    );
    assert_eq!(
        std::fs::read_to_string(tmp.join("notes.txt")).unwrap(),
        wrap,
        ".txt must be untouched"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn dir_skips_vcs_metadata() {
    let tmp = fresh_tmp("dir-git");
    let wrap = format!("// {LONG}\nint x = 0;\n");
    std::fs::write(tmp.join("a.c"), &wrap).unwrap();
    let git = tmp.join(".git/hooks");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("inside.c"), &wrap).unwrap();

    let (code, _, _) = run(&[tmp.to_str().unwrap(), "--column-limit", "40"], b"");
    assert_eq!(code, Some(0));
    assert_eq!(
        std::fs::read_to_string(git.join("inside.c")).unwrap(),
        wrap,
        ".git contents must be skipped"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn dir_does_not_follow_symlinks() {
    let tmp = fresh_tmp("dir-symlink");
    let tree = tmp.join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    let wrap = format!("// {LONG}\nint x = 0;\n");
    // Target lives OUTSIDE the walked tree; a symlink inside points to it.
    let outside = tmp.join("outside.c");
    std::fs::write(&outside, &wrap).unwrap();
    std::os::unix::fs::symlink(&outside, tree.join("link.c")).unwrap();

    let (code, _, _) = run(&[tree.to_str().unwrap(), "--column-limit", "40"], b"");
    assert_eq!(code, Some(0));
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        wrap,
        "symlink target must not be followed/modified"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn explicit_dir_symlink_arg_is_not_expanded() {
    // A symlink whose target is a directory, passed directly on the CLI, must
    // not be walked: "never follow symlinks" applies to the explicit arg too,
    // so files in the target tree stay untouched.
    let tmp = fresh_tmp("arg-dirlink");
    let real = tmp.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let wrap = format!("// {LONG}\nint x = 0;\n");
    std::fs::write(real.join("a.c"), &wrap).unwrap();
    let link = tmp.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let (_code, _, _) = run(&[link.to_str().unwrap(), "--column-limit", "40"], b"");
    assert_eq!(
        std::fs::read_to_string(real.join("a.c")).unwrap(),
        wrap,
        "a dir-symlink arg must not be walked"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn dir_output_order_is_lexical_and_reproducible() {
    let tmp = fresh_tmp("dir-order");
    let wrap = format!("// {LONG}\nint x = 0;\n");
    for name in ["z.c", "a.c", "m.c"] {
        std::fs::write(tmp.join(name), &wrap).unwrap();
    }
    // --dry-run prints one line per file in processing order, without writing.
    let args = [tmp.to_str().unwrap(), "--dry-run", "--column-limit", "40"];
    let (code1, out1, _) = run(&args, b"");
    let (_code2, out2, _) = run(&args, b"");
    assert_eq!(code1, Some(0));
    assert_eq!(out1, out2, "output order must be reproducible");
    let pos = |needle: &str| out1.find(needle).unwrap();
    assert!(
        pos("a.c") < pos("m.c") && pos("m.c") < pos("z.c"),
        "files must be visited in lexical order, got:\n{out1}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extensionless_posix_shell_shebang_is_reflowed() {
    let tmp = fresh_tmp("shebang-sh");
    let script = tmp.join("myscript");
    let orig = format!("#!/bin/sh\n# {LONG}\nx=0\n");
    std::fs::write(&script, &orig).unwrap();
    let (code, _, stderr) = run(&[script.to_str().unwrap(), "--column-limit", "40"], b"");
    assert_eq!(code, Some(0), "stderr={stderr}");
    let out = std::fs::read_to_string(&script).unwrap();
    assert!(
        out.starts_with("#!/bin/sh\n"),
        "shebang must be untouched, got:\n{out}"
    );
    assert!(
        out.lines().count() > orig.lines().count(),
        "comment must wrap, got:\n{out}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extensionless_non_shell_shebang_errors() {
    let tmp = fresh_tmp("shebang-zsh");
    let script = tmp.join("zscript");
    std::fs::write(&script, format!("#!/bin/zsh\n# {LONG}\nz=0\n")).unwrap();
    let (code, _, stderr) = run(&[script.to_str().unwrap(), "--column-limit", "40"], b"");
    assert_eq!(code, Some(2), "non-shell shebang must error");
    assert!(
        stderr.contains("shebang") || stderr.contains("no extension"),
        "stderr={stderr}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extensioned_file_with_shell_shebang_is_not_promoted() {
    // A file WITH an extension is never content-inspected, even if its first
    // line is a shell shebang.
    let tmp = fresh_tmp("shebang-txt");
    let f = tmp.join("notes.txt");
    let orig = format!("#!/bin/sh\n# {LONG}\nx=0\n");
    std::fs::write(&f, &orig).unwrap();
    let (code, _, _) = run(&[f.to_str().unwrap(), "--column-limit", "40"], b"");
    assert_eq!(
        code,
        Some(2),
        ".txt must be rejected by extension, not promoted"
    );
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        orig,
        "must be untouched"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn dir_walk_picks_up_extensionless_shell_scripts() {
    let tmp = fresh_tmp("dir-shebang");
    let script = tmp.join("script");
    let data = tmp.join("data");
    let swrap = format!("#!/bin/sh\n# {LONG}\nx=0\n");
    std::fs::write(&script, &swrap).unwrap();
    // Extensionless, no shell shebang: skipped silently during the walk.
    let dorig = format!("# {LONG}\nplain text\n");
    std::fs::write(&data, &dorig).unwrap();

    let (code, _, stderr) = run(&[tmp.to_str().unwrap(), "--column-limit", "40"], b"");
    assert_eq!(
        code,
        Some(0),
        "non-shell extensionless files must be skipped, not error; stderr={stderr}"
    );
    assert!(
        std::fs::read_to_string(&script).unwrap().lines().count() > swrap.lines().count(),
        "extensionless shell script must be reflowed"
    );
    assert_eq!(
        std::fs::read_to_string(&data).unwrap(),
        dorig,
        "non-shell file untouched"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn to_blocks_converts_line_runs_only_when_asked() {
    let tmp = fresh_tmp("to-blocks");
    let file = tmp.join("a.c");
    let src =
        "int a;\n// first line of the thought\n// second line of it\nint b; // trailing stays\n";

    // Default: style is preserved, so the run stays "//" however it reflows.
    std::fs::write(&file, src).unwrap();
    let (code, _, stderr) = run(&[file.to_str().unwrap()], b"");
    assert_eq!(code, Some(0), "stderr={stderr}");
    let out = std::fs::read_to_string(&file).unwrap();
    assert!(
        !out.contains("/*"),
        "no block may appear without --to-blocks, got:\n{out}"
    );

    // Opt in: the standalone run becomes one block, the trailing "//" does not.
    std::fs::write(&file, src).unwrap();
    let (code, _, stderr) = run(&["--to-blocks", file.to_str().unwrap()], b"");
    assert_eq!(code, Some(0), "stderr={stderr}");
    let out = std::fs::read_to_string(&file).unwrap();
    assert!(
        out.contains("/* first line of the thought second line of it */"),
        "standalone run must become one block, got:\n{out}"
    );
    assert!(
        out.contains("int b; // trailing stays"),
        "trailing // must survive, got:\n{out}"
    );

    // A second run is a no-op: conversion has nothing left to convert.
    let (code, _, _) = run(&["--to-blocks", "--check", file.to_str().unwrap()], b"");
    assert_eq!(code, Some(0), "--to-blocks must settle after one run");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn in_place_write_preserves_restrictive_permissions() {
    use std::os::unix::fs::PermissionsExt;

    // The temp copy the write goes through must never be more permissive than
    // the file it replaces, not even for the duration of the write: it holds a
    // full copy of the source. The final mode is the observable half of that.
    let dir = fresh_tmp("perm");
    let file = dir.join("secret.c");
    std::fs::write(
        &file,
        "/* a comment long enough that reflow has to rewrite it at the column limit below */\nint x;\n",
    )
    .unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();

    // Pin the column limit: the assertion below needs the write to actually
    // happen, and discovery would otherwise let an ambient ".clang-format"
    // anywhere above the test directory decide whether it does.
    let (code, _, stderr) = run(&["--column-limit", "40", file.to_str().unwrap()], b"");
    assert_eq!(code, Some(0), "write failed: {stderr}");
    assert!(
        std::fs::read_to_string(&file).unwrap().lines().count() > 2,
        "the comment should have been reflowed onto more lines"
    );
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "permissions must survive the rename");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The set of supported extensions is written down four times: the match arms
/// in "detect_language", the error message beside them, the "--help" text, and
/// the README. Only the first two share a constant; the other two are prose, so
/// this is what keeps them from drifting apart. Comparison is case-folded,
/// since the tool folds too: prose may spell out ".S" where the constant has
/// "s", and that is the same extension, not a discrepancy.
#[test]
fn extension_list_is_consistent_across_code_help_and_readme() {
    use commentflow::parse::{SUPPORTED_EXTENSIONS, detect_language};

    // Every listed extension is actually accepted, in either case.
    for ext in SUPPORTED_EXTENSIONS {
        for spelling in [ext.to_string(), ext.to_uppercase()] {
            let path = PathBuf::from(format!("probe.{spelling}"));
            assert!(
                detect_language(&path).is_ok(),
                "listed extension is rejected: .{spelling}"
            );
        }
    }

    /// Every ".ext" token in one paragraph of prose, case-folded and deduped.
    fn quoted_extensions(text: &str, marker: &str) -> Vec<String> {
        let tail = text.split(marker).nth(1).unwrap_or_else(|| {
            panic!("marker {marker:?} not found; the prose describing extensions moved")
        });
        let paragraph = tail.split("\n\n").next().unwrap_or(tail);
        let mut found: Vec<String> = paragraph
            .split(|c: char| c.is_whitespace() || c == '`')
            .filter_map(|tok| {
                let tok = tok.trim_end_matches([',', '.', ':']);
                let rest = tok.strip_prefix('.')?;
                (!rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '+'))
                    .then(|| rest.to_ascii_lowercase())
            })
            .collect();
        found.sort();
        found.dedup();
        found
    }

    let mut expected: Vec<String> = SUPPORTED_EXTENSIONS
        .iter()
        .map(|e| (*e).to_string())
        .collect();
    expected.sort();

    let (_, help, _) = run(&["--help"], b"");
    assert_eq!(
        quoted_extensions(&help, "Extensions"),
        expected,
        "--help text does not match SUPPORTED_EXTENSIONS"
    );

    let readme =
        std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("README.md"))
            .expect("read README.md");
    assert_eq!(
        quoted_extensions(&readme, "Supported extensions"),
        expected,
        "README does not match SUPPORTED_EXTENSIONS"
    );
}

/// A run that must finish: the regressions it guards are reads that block.
#[cfg(unix)]
fn run_bounded(args: &[&str]) -> (Option<i32>, String) {
    let mut child = Command::new(bin())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            panic!("commentflow {args:?} hung");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[cfg(unix)]
fn mkfifo(path: &std::path::Path) {
    let status = Command::new("mkfifo").arg(path).status().expect("mkfifo");
    assert!(status.success());
}

/// A file the forced limit of 40 would rewrite.
fn wrappable(path: &std::path::Path) -> String {
    let src = format!("// {LONG}\nint x = 0;\n");
    std::fs::write(path, &src).unwrap();
    src
}

fn rewrite_at_40(path: &std::path::Path) -> (Option<i32>, String) {
    let (code, _, stderr) = run(&["--column-limit", "40", path.to_str().unwrap()], b"");
    (code, stderr)
}

fn entry_count(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[cfg(unix)]
#[test]
fn hard_linked_file_is_refused() {
    let dir = fresh_tmp("hardlink");
    let file = dir.join("a.c");
    let src = wrappable(&file);
    std::fs::hard_link(&file, dir.join("b.c")).unwrap();

    let (code, stderr) = rewrite_at_40(&file);
    assert_eq!(code, Some(2), "stderr={stderr}");
    assert!(stderr.contains("hard links"), "stderr={stderr}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), src);
    assert_eq!(entry_count(&dir), 2, "no temp file may remain");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_only_file_is_refused() {
    let dir = fresh_tmp("readonly");
    let file = dir.join("a.c");
    let src = wrappable(&file);
    let writable = std::fs::metadata(&file).unwrap().permissions();
    let mut frozen = writable.clone();
    frozen.set_readonly(true);
    std::fs::set_permissions(&file, frozen).unwrap();

    let (code, stderr) = rewrite_at_40(&file);
    assert_eq!(code, Some(2), "stderr={stderr}");
    assert!(stderr.contains("read-only"), "stderr={stderr}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), src);
    assert_eq!(entry_count(&dir), 1);
    std::fs::set_permissions(&file, writable).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn rewrite_preserves_supplementary_group() {
    use std::os::unix::fs::{MetadataExt, fchown};

    let dir = fresh_tmp("group");
    let file = dir.join("a.c");
    wrappable(&file);
    let own = std::fs::metadata(&file).unwrap().gid();
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let handle = std::fs::File::open(&file).unwrap();
    let other = status
        .lines()
        .find_map(|l| l.strip_prefix("Groups:"))
        .into_iter()
        .flat_map(str::split_whitespace)
        .filter_map(|g| g.parse::<u32>().ok())
        .find(|&g| g != own && fchown(&handle, None, Some(g)).is_ok());
    let Some(group) = other else {
        eprintln!("skip: no supplementary group to hand the file to");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let (code, stderr) = rewrite_at_40(&file);
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert_eq!(std::fs::metadata(&file).unwrap().gid(), group);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The kernel's on-disk ACL: u::rw-, u:12345:r--, g::r--, m::r--, o::---.
#[cfg(target_os = "linux")]
fn sample_acl() -> Vec<u8> {
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in [
        (0x01u16, 6u16, u32::MAX),
        (0x02, 4, 12345),
        (0x04, 4, u32::MAX),
        (0x10, 4, u32::MAX),
        (0x20, 0, u32::MAX),
    ] {
        acl.extend(tag.to_le_bytes());
        acl.extend(perm.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    acl
}

#[cfg(target_os = "linux")]
#[test]
fn rewrite_preserves_xattrs_and_acl() {
    let dir = fresh_tmp("xattr");
    let file = dir.join("a.c");
    let src = wrappable(&file);
    if xattr::set(&file, "user.note", b"keep me").is_err()
        || xattr::set(&file, "system.posix_acl_access", &sample_acl()).is_err()
    {
        eprintln!("skip: filesystem without xattr or ACL support");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    let (code, stderr) = rewrite_at_40(&file);
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert_ne!(std::fs::read_to_string(&file).unwrap(), src);
    assert_eq!(
        xattr::get(&file, "user.note").unwrap().as_deref(),
        Some(&b"keep me"[..])
    );
    assert_eq!(
        xattr::get(&file, "system.posix_acl_access").unwrap(),
        Some(sample_acl())
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn rewrite_does_not_pick_up_the_directory_default_acl() {
    use std::os::unix::fs::PermissionsExt;

    let dir = fresh_tmp("default-acl");
    let file = dir.join("a.c");
    wrappable(&file);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
    if xattr::set(&dir, "system.posix_acl_default", &sample_acl()).is_err() {
        eprintln!("skip: filesystem without ACL support");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    let (code, stderr) = rewrite_at_40(&file);
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert_eq!(
        xattr::get(&file, "system.posix_acl_access").unwrap(),
        None,
        "the named user of the default ACL must not gain access"
    );
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn long_file_name_is_rewritten() {
    let dir = fresh_tmp("longname");
    let file = dir.join(format!("{}.c", "n".repeat(250)));
    if std::fs::write(&file, "").is_err() {
        eprintln!("skip: path too long for this platform");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let src = wrappable(&file);
    let (code, stderr) = rewrite_at_40(&file);
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert_ne!(std::fs::read_to_string(&file).unwrap(), src);
    assert_eq!(entry_count(&dir), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn style_file_spellings_and_encodings() {
    let cases: [(&str, &[u8]); 3] = [
        ("_clang-format", b"ColumnLimit: 40\n"),
        (".clang-format", b"\xef\xbb\xbfColumnLimit: 40\n"),
        (".clang-format", b"# caf\xe9\nColumnLimit: 40\n"),
    ];
    for (name, bytes) in cases {
        let dir = fresh_tmp("style");
        std::fs::write(dir.join(name), bytes).unwrap();
        let file = dir.join("a.c");
        wrappable(&file);
        let (code, _, stderr) = run(&["--check", file.to_str().unwrap()], b"");
        assert_eq!(code, Some(1), "{name} {bytes:?}: stderr={stderr}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn unusable_style_file_is_an_error() {
    let oversized = fresh_tmp("style-big");
    std::fs::write(oversized.join(".clang-format"), vec![b'#'; (1 << 20) + 1]).unwrap();
    let directory = fresh_tmp("style-dir");
    std::fs::create_dir(directory.join(".clang-format")).unwrap();

    for dir in [oversized, directory] {
        let file = dir.join("a.c");
        let src = wrappable(&file);
        let (code, _, stderr) = run(&[file.to_str().unwrap()], b"");
        assert_eq!(code, Some(2), "stderr={stderr}");
        assert!(stderr.contains(".clang-format"), "stderr={stderr}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), src);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(unix)]
#[test]
fn dangling_style_symlink_is_an_error() {
    let dir = fresh_tmp("style-dangling");
    std::os::unix::fs::symlink("nowhere", dir.join(".clang-format")).unwrap();
    let file = dir.join("a.c");
    let src = wrappable(&file);
    let (code, _, stderr) = run(&[file.to_str().unwrap()], b"");
    assert_eq!(code, Some(2), "stderr={stderr}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), src);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn special_files_are_rejected_without_blocking() {
    // As the style file.
    for device in [false, true] {
        let dir = fresh_tmp("style-special");
        let style = dir.join(".clang-format");
        if device {
            std::os::unix::fs::symlink("/dev/zero", &style).unwrap();
        } else {
            mkfifo(&style);
        }
        let file = dir.join("a.c");
        wrappable(&file);
        let (code, stderr) = run_bounded(&[file.to_str().unwrap()]);
        assert_eq!(code, Some(2), "stderr={stderr}");
        assert!(stderr.contains("regular file"), "stderr={stderr}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // As the input, with and without an extension: the latter is sniffed.
    let dir = fresh_tmp("input-fifo");
    for name in ["pipe.c", "pipe"] {
        let fifo = dir.join(name);
        mkfifo(&fifo);
        let (code, stderr) = run_bounded(&[fifo.to_str().unwrap()]);
        assert_eq!(code, Some(2), "stderr={stderr}");
        assert!(stderr.contains("regular file"), "stderr={stderr}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Argument sets that each end in a write to stdout.
fn stdout_writers(file: &str) -> [Vec<&str>; 4] {
    [
        vec!["--help"],
        vec!["--diff", "--column-limit", "40", file],
        vec!["--dry-run", "--column-limit", "40", file],
        vec!["--column-limit", "40", "--lang", "c", "-"],
    ]
}

fn run_into(args: &[&str], stdout: Stdio) -> (Option<i32>, String) {
    let mut child = Command::new(bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    // Unterminated, so it sits in the line buffer until flushed.
    let _ = child.stdin.take().unwrap().write_all(b"int x;");
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn closed_stdout_pipe_is_success() {
    let dir = fresh_tmp("epipe");
    let file = dir.join("a.c");
    wrappable(&file);
    for args in stdout_writers(file.to_str().unwrap()) {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let (code, stderr) = run_into(&args, writer.into());
        assert_eq!(code, Some(0), "{args:?}: stderr={stderr}");
        assert!(!stderr.contains("panic"), "{args:?}: stderr={stderr}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn full_stdout_is_reported() {
    let dir = fresh_tmp("devfull");
    let file = dir.join("a.c");
    wrappable(&file);
    for args in stdout_writers(file.to_str().unwrap()) {
        let full = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let (code, stderr) = run_into(&args, full.into());
        assert_eq!(code, Some(2), "{args:?}: stderr={stderr}");
        assert!(!stderr.contains("panic"), "{args:?}: stderr={stderr}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn diff_marks_a_missing_final_newline() {
    let dir = fresh_tmp("diff-eof");
    let file = dir.join("a.c");
    let src = format!("int x;\n// {LONG}");
    std::fs::write(&file, &src).unwrap();
    let path = file.to_str().unwrap();

    let (code, diff, stderr) = run(&["--diff", "--column-limit", "40", path], b"");
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert!(diff.starts_with(&format!("--- {path}\n+++ {path}\n@@ -1,2 +1,")));
    assert_eq!(
        diff.matches("\n\\ No newline at end of file\n").count(),
        2,
        "both sides end without a newline:\n{diff}"
    );

    // "patch" is the consumer that matters; not every platform ships it.
    if cfg!(target_os = "linux") {
        let (_, expected, _) = run(
            &["-", "--lang", "c", "--column-limit", "40"],
            src.as_bytes(),
        );
        let patch_file = dir.join("a.diff");
        std::fs::write(&patch_file, &diff).unwrap();
        let patched = dir.join("patched.c");
        let status = Command::new("patch")
            .arg("-s")
            .arg("-o")
            .arg(&patched)
            .arg(&file)
            .arg(&patch_file)
            .status();
        if let Ok(status) = status {
            assert!(status.success(), "patch rejected:\n{diff}");
            assert_eq!(std::fs::read_to_string(&patched).unwrap(), expected);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn files_from_skips_symlinks_that_leave_the_current_directory() {
    use std::os::unix::fs::symlink;

    let dir = fresh_tmp("ff-escape");
    let work = dir.join("work");
    std::fs::create_dir(&work).unwrap();
    let outside = dir.join("outside.c");
    let src = wrappable(&outside);
    let inside = work.join("inside.c");
    wrappable(&inside);
    symlink("../outside.c", work.join("escape.c")).unwrap();
    symlink("inside.c", work.join("local.c")).unwrap();
    symlink("..", work.join("up")).unwrap();
    std::fs::create_dir(dir.join("sub")).unwrap();
    symlink("../sub", work.join("down")).unwrap();
    std::fs::write(
        work.join("list"),
        "escape.c\nlocal.c\nup/outside.c\ndown/../outside.c\n",
    )
    .unwrap();

    let in_work = |args: &[&str]| {
        Command::new(bin())
            .current_dir(&work)
            .args(["--column-limit", "40"])
            .args(args)
            .output()
            .unwrap()
    };
    let out = in_work(&["--files-from", "list"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert!(
        stderr.contains("escape.c")
            && stderr.contains("up/outside.c")
            && stderr.contains("down/../outside.c")
            && stderr.contains("skipping"),
        "stderr={stderr}"
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), src);
    assert_ne!(
        std::fs::read_to_string(&inside).unwrap(),
        src,
        "a symlink that stays inside is still followed"
    );

    // Naming it on the command line is deliberate and follows it.
    assert_eq!(in_work(&["escape.c"]).status.code(), Some(0));
    assert_ne!(std::fs::read_to_string(&outside).unwrap(), src);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn files_from_skips_an_escape_spelled_through_a_symlinked_cwd() {
    let tmp = fresh_tmp("ff-logical-cwd");
    let proj = tmp.join("real");
    let outside = tmp.join("outside");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let src = wrappable(&outside.join("v.c"));
    std::os::unix::fs::symlink(&outside, proj.join("dl")).unwrap();
    std::os::unix::fs::symlink(&proj, tmp.join("logical")).unwrap();

    let list = format!("{}\n", tmp.join("logical/dl/v.c").display());
    std::fs::write(tmp.join("list"), list).unwrap();
    let out = Command::new(bin())
        .args(["--column-limit", "40", "--files-from"])
        .arg(tmp.join("list"))
        .current_dir(&proj)
        .output()
        .unwrap();

    assert!(String::from_utf8_lossy(&out.stderr).contains("skipping"));
    assert_eq!(std::fs::read_to_string(outside.join("v.c")).unwrap(), src);
    let _ = std::fs::remove_dir_all(&tmp);
}

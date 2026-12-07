//! Inputs that once lost comment text, broke the code around it, or crashed.
//! "pipeline" also asserts that a second pass changes nothing.

mod common;

use common::{detect, pipeline};

fn c(src: &str, limit: usize) -> String {
    pipeline(src, detect("t.c"), limit)
}

fn rust(src: &str) -> String {
    pipeline(src, detect("t.rs"), 80)
}

#[test]
fn closer_line_keeps_content_stars() {
    for (last, kept) in [
        ("*ptr", "*ptr"),
        ("**argv is not touched", "**argv is not touched"),
        ("char *", "char *"),
    ] {
        let src = format!(
            "/* The parameter is a pointer and the caller owns it, so deref it as\n * {last} */\n"
        );
        let out = c(&src, 60);
        assert!(out.contains(kept), "lost {kept:?}:\n{out}");
    }
}

#[test]
fn starred_closer_stays_decoration() {
    let out = c(
        "/** A description that is long enough to need wrapping at forty,\n * truly. **/\n",
        40,
    );
    assert!(!out.contains("truly. *\n"), "stray star:\n{out}");
}

#[test]
fn trailing_space_before_closer_is_not_a_list_item() {
    let out = c(
        "/* The default value of this field, when nothing was configured, is\n * 1. */\n",
        80,
    );
    assert!(out.contains("configured, is 1."), "{out}");
}

#[test]
fn trailing_space_inside_a_block_is_not_a_list_item() {
    let out = c("/* see )\n1. \t\n*/\n", 80);
    assert!(out.contains("see ) 1."), "{out}");
}

#[test]
fn four_slashes_stay_a_plain_comment() {
    let src = "fn f() {\n    //// commented-out doc comment that is much too long to fit within the limit of eighty\n}\n";
    let out = rust(src);
    assert!(out.contains("commented-out doc comment"), "{out}");
    for line in out.lines().filter(|l| l.contains("//")) {
        assert!(line.trim_start().starts_with("//// "), "{out}");
    }
}

#[test]
fn rust_doc_fence_is_preserved() {
    let src = "/// ```\n/// let x = compute_the_total_value(first_argument, second_argument); // this must equal forty two\n/// ```\nfn f() {}\n";
    assert_eq!(rust(src), src);
}

#[test]
fn rust_doc_lines_merge() {
    let out = rust("/// short line one\n/// short line two\nfn f() {}\n");
    assert_eq!(out, "/// short line one short line two\nfn f() {}\n");
}

#[test]
fn kernel_doc_conversion_keeps_layout() {
    for layout in [
        " * @param x the mode, one of:\n *   - 0 off\n *   - 1 on\n",
        " * @return status:\n *   | 0 | ok  |\n *   | 1 | bad |\n",
        " * @param x sample\n * ```\n * a = 1;\n * ```\n",
        " * @param x value\n *     code();\n",
    ] {
        let src = format!("/**\n{layout} */\n");
        assert_eq!(c(&src, 80), src);
    }
}

#[test]
fn deep_syntax_tree_does_not_overflow_the_stack() {
    let src = format!("int x = 1{}; /* sum */\n", "+1".repeat(100_000));
    assert_eq!(c(&src, 80), src);
}

#[test]
fn list_marker_keeps_its_text() {
    let src = "// See the references below\n// 1. https://example.com/a/very/long/path/to/some/specification/document/section-4.2.html\n";
    let out = c(src, 80);
    assert!(out.contains("// 1. https://"), "{out}");
}

#[test]
fn wrapping_does_not_start_a_line_with_a_list_marker() {
    let out = c("// the sentinel value is chosen as minus - 1 here\n", 40);
    assert!(!out.contains("// - 1"), "{out}");
}

#[test]
fn wrapping_does_not_forge_a_directive() {
    for (lang, src, forged) in [
        (
            "t.c",
            "// This table is aligned by hand so use clang-format off\nint a;\n",
            "// clang-format off",
        ),
        (
            "t.c",
            "// the checker is silenced here, see NOLINTBEGIN for it.\nint a;\n",
            "// NOLINTBEGIN",
        ),
        (
            "t.sh",
            "# the checker is silenced here, see shellcheck disable=SC2086\n",
            "# shellcheck",
        ),
    ] {
        let out = pipeline(src, detect(lang), 40);
        assert!(!out.contains(forged), "{out}");
    }
}

#[test]
fn indented_one_line_block_passes_through() {
    let src = "/*    Layout note: the header precedes the payload and the trailer follows the payload always. */\n";
    assert_eq!(c(src, 80), src);
}

#[test]
fn many_return_boundaries_are_linear() {
    // Takes about half a minute when each candidate rescans the paragraph.
    let src = format!("/* {}*/\n", "a. Return ".repeat(40_000));
    let start = std::time::Instant::now();
    c(&src, 80);
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

#[test]
fn stacked_bookends_strip_in_one_pass() {
    assert_eq!(
        c("int x;\n/* === --- Title --- === */\n", 80),
        "int x;\n/* Title */\n"
    );
}

#[test]
fn very_deep_bookends_pass_through() {
    let src = format!(
        "int x;\n// {}title{}\n",
        "=== ".repeat(12),
        " ===".repeat(12)
    );
    assert_eq!(c(&src, 200), src);
}

#[test]
fn rustdoc_block_hard_break_is_preserved() {
    let src = "/** first line\\\n * second line\n */\nfn f() {}\n";
    assert_eq!(rust(src), src);
}

#[test]
fn drifted_parameter_comments_stay_separate() {
    let out = c(
        "void f(int a,\n       /* first note */\n       /* second note */\n       int b) /* the b */\n{\n}\n",
        80,
    );
    assert!(out.contains("/* first note */"), "{out}");
    assert!(out.contains("/* second note */"), "{out}");
}

#[test]
fn manpage_move_after_another_comment_does_not_abort() {
    c(
        "/* header\n */ int f(void) /*\n * DESCRIPTION\n *   does x\n * RETURNS\n *   zero\n */\n{ return 0; }\n",
        80,
    );
}

#[test]
fn rustdoc_setext_underline_keeps_its_own_line() {
    let src = "/// Heading\n/// ===\n/// text\n/// ---\n/// more\nfn f() {}\n";
    assert_eq!(rust(src), src);
}

#[test]
fn rustdoc_hard_breaks_survive() {
    for end in ["  ", "\\"] {
        let src = format!("/// one{end}\n/// two\nfn f() {{}}\n");
        assert_eq!(rust(&src), src);
    }
}

#[test]
fn rustdoc_pre_block_stays_verbatim() {
    let src = "/// <pre>\n///  a\n/// b\n/// </pre>\nfn f() {}\n";
    assert_eq!(rust(src), src);
}

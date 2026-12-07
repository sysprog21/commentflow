use similar::{ChangeTag, TextDiff};
use std::io;
use std::path::Path;

use crate::cli::with_stdout;

/// Print a unified diff to stdout, hunk by hunk.
pub fn print_unified(original: &str, modified: &str, path: &Path) -> io::Result<()> {
    // Split on "\n" alone, which is what "patch" calls a line: "from_lines"
    // also breaks at a bare "\r".
    let old: Vec<&str> = original.split_inclusive('\n').collect();
    let new: Vec<&str> = modified.split_inclusive('\n').collect();
    let diff = TextDiff::from_slices(&old, &new);
    let name = path.display();
    with_stdout(|out| {
        writeln!(out, "--- {name}\n+++ {name}")?;
        for group in diff.grouped_ops(3) {
            // An empty group would mean no hunk to print. "similar" does not
            // emit one, but this runs over arbitrary user files, so skip rather
            // than panic in a tool whose whole job is not to damage the run.
            let (Some(first), Some(last)) = (group.first(), group.last()) else {
                continue;
            };
            let old_start = first.as_tag_tuple().1.start + 1;
            let old_len = last.as_tag_tuple().1.end - first.as_tag_tuple().1.start;
            let new_start = first.as_tag_tuple().2.start + 1;
            let new_len = last.as_tag_tuple().2.end - first.as_tag_tuple().2.start;
            writeln!(out, "@@ -{old_start},{old_len} +{new_start},{new_len} @@")?;
            for op in group {
                for change in diff.iter_changes(&op) {
                    let sigil = match change.tag() {
                        ChangeTag::Delete => '-',
                        ChangeTag::Insert => '+',
                        ChangeTag::Equal => ' ',
                    };
                    write!(out, "{sigil}{}", change.value())?;
                    if !change.value().ends_with('\n') {
                        out.write_all(b"\n\\ No newline at end of file\n")?;
                    }
                }
            }
        }
        Ok(())
    })
}

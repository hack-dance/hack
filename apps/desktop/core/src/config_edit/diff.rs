//! A small line diff for the dock's change count and for the patch a Reload
//! copies to the clipboard. Config files are small; very large inputs fall
//! back to a whole-file replacement rather than a slow diff.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line<'a> {
    Same(&'a str),
    Removed(&'a str),
    Added(&'a str),
}

const MAX_CELLS: usize = 4_000_000;

fn lines<'a>(a: &'a str, b: &'a str) -> Vec<Line<'a>> {
    // Each line keeps its own terminator, so a missing final newline or a
    // CRLF/LF change is a difference too.
    let a: Vec<&str> = a.split_inclusive('\n').collect();
    let b: Vec<&str> = b.split_inclusive('\n').collect();
    // Trim the common head and tail first; most edits touch a few lines.
    let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (mid_a, mid_b) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let mut out: Vec<Line<'a>> = a[..head].iter().map(|line| Line::Same(line)).collect();
    if mid_a.len().saturating_mul(mid_b.len()) > MAX_CELLS {
        out.extend(mid_a.iter().map(|line| Line::Removed(line)));
        out.extend(mid_b.iter().map(|line| Line::Added(line)));
    } else {
        let (n, m) = (mid_a.len(), mid_b.len());
        let mut table = vec![0usize; (n + 1) * (m + 1)];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                table[i * (m + 1) + j] = if mid_a[i] == mid_b[j] {
                    table[(i + 1) * (m + 1) + j + 1] + 1
                } else {
                    table[(i + 1) * (m + 1) + j].max(table[i * (m + 1) + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && mid_a[i] == mid_b[j] {
                out.push(Line::Same(mid_a[i]));
                i += 1;
                j += 1;
            } else if i < n
                && (j == m || table[(i + 1) * (m + 1) + j] >= table[i * (m + 1) + j + 1])
            {
                out.push(Line::Removed(mid_a[i]));
                i += 1;
            } else {
                out.push(Line::Added(mid_b[j]));
                j += 1;
            }
        }
    }
    out.extend(a[a.len() - tail..].iter().map(|line| Line::Same(line)));
    out
}

/// Lines changed between `a` and `b`: a replaced line counts once.
pub fn changed_lines(a: &str, b: &str) -> usize {
    if a == b {
        return 0;
    }
    let diff = lines(a, b);
    let removed = diff
        .iter()
        .filter(|line| matches!(line, Line::Removed(_)))
        .count();
    let added = diff
        .iter()
        .filter(|line| matches!(line, Line::Added(_)))
        .count();
    removed.max(added).max(1)
}

/// Removed and added line counts, for "+3 −1".
pub fn counts(a: &str, b: &str) -> (usize, usize) {
    let diff = lines(a, b);
    (
        diff.iter()
            .filter(|line| matches!(line, Line::Added(_)))
            .count(),
        diff.iter()
            .filter(|line| matches!(line, Line::Removed(_)))
            .count(),
    )
}

/// A unified diff with three lines of context.
pub fn unified(name: &str, a: &str, b: &str) -> String {
    const CONTEXT: usize = 3;
    let diff = lines(a, b);
    let mut out = format!("--- a/{name}\n+++ b/{name}\n");
    let changed: Vec<usize> = diff
        .iter()
        .enumerate()
        .filter(|(_, line)| !matches!(line, Line::Same(_)))
        .map(|(index, _)| index)
        .collect();
    let mut index = 0;
    while index < changed.len() {
        let start = changed[index].saturating_sub(CONTEXT);
        let mut end = changed[index] + 1;
        while index + 1 < changed.len() && changed[index + 1] <= end + 2 * CONTEXT {
            index += 1;
            end = changed[index] + 1;
        }
        let end = (end + CONTEXT).min(diff.len());
        let old_start = diff[..start]
            .iter()
            .filter(|line| !matches!(line, Line::Added(_)))
            .count();
        let new_start = diff[..start]
            .iter()
            .filter(|line| !matches!(line, Line::Removed(_)))
            .count();
        let hunk = &diff[start..end];
        let old_len = hunk
            .iter()
            .filter(|line| !matches!(line, Line::Added(_)))
            .count();
        let new_len = hunk
            .iter()
            .filter(|line| !matches!(line, Line::Removed(_)))
            .count();
        out.push_str(&format!(
            "@@ -{},{old_len} +{},{new_len} @@\n",
            old_start + 1,
            new_start + 1
        ));
        for line in hunk {
            let (mark, text) = match line {
                Line::Same(text) => (' ', *text),
                Line::Removed(text) => ('-', *text),
                Line::Added(text) => ('+', *text),
            };
            out.push(mark);
            out.push_str(text);
            if !text.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_unified_hunks() {
        let a = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let b = "a\nb\nc\nD\ne\nf\ng\nh\ni\n";
        assert_eq!(changed_lines(a, b), 2);
        assert_eq!(counts(a, b), (2, 1));
        let patch = unified("hack.config.json", a, b);
        assert_eq!(
            patch,
            "--- a/hack.config.json\n+++ b/hack.config.json\n@@ -1,8 +1,9 @@\n a\n b\n c\n-d\n+D\n e\n f\n g\n h\n+i\n"
        );
        assert_eq!(changed_lines(a, a), 0);
    }

    #[test]
    fn final_newlines_and_line_endings_are_part_of_the_patch() {
        assert_eq!(
            unified("f", "{}", "{}\n"),
            "--- a/f\n+++ b/f\n@@ -1,1 +1,1 @@\n-{}\n\\ No newline at end of file\n+{}\n"
        );
        assert_eq!(changed_lines("{}", "{}\n"), 1);
        assert_eq!(changed_lines("a\nb\n", "a\r\nb\n"), 1);
        let patch = unified("f", "a\nb", "a\nc");
        assert!(
            patch.ends_with("-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n")
        );
    }
}

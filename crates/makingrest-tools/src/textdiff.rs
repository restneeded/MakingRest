//! A unified diff of two texts, for the tools that show what changed instead of a whole
//! file. It runs in process, so it works without git and on text that is in no commit.

/// Unchanged lines shown on each side of a change.
const CONTEXT: usize = 3;
/// Most line edits searched for between the first and the last difference. Past this the
/// whole stretch is shown as replaced, which is still right, only longer. The search
/// keeps about this many squared numbers.
const MAX_EDITS: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    /// The same line in both: its place in the old text and in the new one.
    Same(usize, usize),
    Removed(usize),
    Added(usize),
}

pub(crate) struct Diff {
    pub added: usize,
    pub removed: usize,
    /// The hunks, each line ended with a line break.
    pub text: String,
}

/// What changed from `old` to `new`, or None when they are the same.
pub(crate) fn unified(old: &str, new: &str) -> Option<Diff> {
    if old == new {
        return None;
    }
    let a: Vec<&str> = old.split_inclusive('\n').collect();
    let b: Vec<&str> = new.split_inclusive('\n').collect();
    let ops = line_ops(&a, &b);
    let added = ops.iter().filter(|o| matches!(o, Op::Added(_))).count();
    let removed = ops.iter().filter(|o| matches!(o, Op::Removed(_))).count();
    if old.replace("\r\n", "\n") == new.replace("\r\n", "\n") {
        return Some(Diff {
            added,
            removed,
            text: "[only the line endings changed]\n".into(),
        });
    }
    let mut text = String::new();
    let mut at = 0;
    while let Some(first) = ops[at..].iter().position(|o| !matches!(o, Op::Same(..))) {
        let first = at + first;
        let start = first.saturating_sub(CONTEXT).max(at);
        // Changes closer than two contexts apart share a hunk.
        let mut last = first;
        for (i, op) in ops.iter().enumerate().skip(first) {
            if !matches!(op, Op::Same(..)) {
                last = i;
            } else if i - last > 2 * CONTEXT {
                break;
            }
        }
        let end = (last + 1 + CONTEXT).min(ops.len());
        push_hunk(&mut text, &ops, start, end, &a, &b);
        at = end;
    }
    Some(Diff {
        added,
        removed,
        text,
    })
}

fn push_hunk(text: &mut String, ops: &[Op], start: usize, end: usize, a: &[&str], b: &[&str]) {
    let count = |ops: &[Op], old: bool| {
        ops.iter()
            .filter(|o| match o {
                Op::Same(..) => true,
                Op::Removed(_) => old,
                Op::Added(_) => !old,
            })
            .count()
    };
    // A side with no lines names the line before it, as diff does.
    let side = |old: bool| {
        let before = count(&ops[..start], old);
        let lines = count(&ops[start..end], old);
        (if lines == 0 { before } else { before + 1 }, lines)
    };
    let ((old_at, old_lines), (new_at, new_lines)) = (side(true), side(false));
    text.push_str(&format!(
        "@@ -{old_at},{old_lines} +{new_at},{new_lines} @@\n"
    ));
    for op in &ops[start..end] {
        let (mark, line) = match *op {
            Op::Same(i, _) => (' ', a[i]),
            Op::Removed(i) => ('-', a[i]),
            Op::Added(i) => ('+', b[i]),
        };
        text.push(mark);
        text.push_str(line.trim_end_matches(['\r', '\n']));
        text.push('\n');
        if !line.ends_with('\n') {
            text.push_str("\\ No newline at end of file\n");
        }
    }
}

fn line_ops(a: &[&str], b: &[&str]) -> Vec<Op> {
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a_end, b_end) = (a.len() - tail, b.len() - tail);
    let mut ops: Vec<Op> = (0..head).map(|i| Op::Same(i, i)).collect();
    match shortest_edits(&a[head..a_end], &b[head..b_end]) {
        Some(middle) => ops.extend(middle.into_iter().map(|op| match op {
            Op::Same(i, j) => Op::Same(i + head, j + head),
            Op::Removed(i) => Op::Removed(i + head),
            Op::Added(j) => Op::Added(j + head),
        })),
        None => {
            ops.extend((head..a_end).map(Op::Removed));
            ops.extend((head..b_end).map(Op::Added));
        }
    }
    ops.extend((0..tail).map(|i| Op::Same(a_end + i, b_end + i)));
    ops
}

/// Myers' shortest edit script, or None when it takes more than `MAX_EDITS` edits.
fn shortest_edits(a: &[&str], b: &[&str]) -> Option<Vec<Op>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let limit = MAX_EDITS.min(a.len() + b.len()) as isize;
    let mid = limit + 1;
    let at = |k: isize| (mid + k) as usize;
    // The furthest place in `a` reached on each diagonal `x - y`.
    let mut reach = vec![0i32; (2 * mid + 1) as usize];
    // `reach` before each round, diagonals -d to d only.
    let mut rounds: Vec<Vec<i32>> = Vec::new();
    let down = |reach: &dyn Fn(isize) -> i32, k: isize, d: isize| {
        k == -d || (k != d && reach(k - 1) < reach(k + 1))
    };
    let mut found = None;
    'search: for d in 0..=limit {
        rounds.push(reach[at(-d)..=at(d)].to_vec());
        for k in (-d..=d).step_by(2) {
            let mut x = if down(&|k| reach[at(k)], k, d) {
                reach[at(k + 1)] as isize
            } else {
                reach[at(k - 1)] as isize + 1
            };
            while x < n && x - k < m && x - k >= 0 && a[x as usize] == b[(x - k) as usize] {
                x += 1;
            }
            reach[at(k)] = x as i32;
            if x >= n && x - k >= m {
                found = Some(d);
                break 'search;
            }
        }
    }
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..=found?).rev() {
        if d == 0 {
            break;
        }
        let round = &rounds[d as usize];
        let before = |k: isize| round[(k + d) as usize];
        let k = x - y;
        let from_k = if down(&before, k, d) { k + 1 } else { k - 1 };
        let from_x = before(from_k) as isize;
        let from_y = from_x - from_k;
        while x > from_x && y > from_y {
            x -= 1;
            y -= 1;
            ops.push(Op::Same(x as usize, y as usize));
        }
        if from_k == k + 1 {
            y -= 1;
            ops.push(Op::Added(y as usize));
        } else {
            x -= 1;
            ops.push(Op::Removed(x as usize));
        }
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        ops.push(Op::Same(x as usize, y as usize));
    }
    ops.reverse();
    Some(ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both texts, rebuilt from the edit script.
    fn rebuilt(old: &str, new: &str) -> (String, String, usize) {
        let a: Vec<&str> = old.split_inclusive('\n').collect();
        let b: Vec<&str> = new.split_inclusive('\n').collect();
        let (mut left, mut right, mut edits) = (String::new(), String::new(), 0);
        for op in line_ops(&a, &b) {
            match op {
                Op::Same(i, j) => {
                    assert_eq!(a[i], b[j]);
                    left.push_str(a[i]);
                    right.push_str(b[j]);
                }
                Op::Removed(i) => {
                    left.push_str(a[i]);
                    edits += 1;
                }
                Op::Added(j) => {
                    right.push_str(b[j]);
                    edits += 1;
                }
            }
        }
        (left, right, edits)
    }

    #[test]
    fn an_edit_script_rebuilds_both_texts_with_the_fewest_edits() {
        // Every pair of texts of up to 5 lines over two different lines, checked against
        // the longest common subsequence.
        let mut texts = vec![Vec::new()];
        for len in 1..=5u32 {
            for bits in 0..2u32.pow(len) {
                texts.push((0..len).map(|i| bits >> i & 1).collect::<Vec<u32>>());
            }
        }
        let shown = |t: &[u32]| t.iter().map(|l| format!("{l}\n")).collect::<String>();
        for x in &texts {
            for y in &texts {
                let mut common = vec![vec![0usize; y.len() + 1]; x.len() + 1];
                for i in 0..x.len() {
                    for j in 0..y.len() {
                        common[i + 1][j + 1] = if x[i] == y[j] {
                            common[i][j] + 1
                        } else {
                            common[i][j + 1].max(common[i + 1][j])
                        };
                    }
                }
                let (old, new) = (shown(x), shown(y));
                let (left, right, edits) = rebuilt(&old, &new);
                assert_eq!((&left, &right), (&old, &new));
                assert_eq!(
                    edits,
                    x.len() + y.len() - 2 * common[x.len()][y.len()],
                    "{x:?} {y:?}"
                );
            }
        }
    }

    #[test]
    fn hunks_carry_line_numbers_and_only_nearby_lines() {
        let old: String = (1..=40).map(|i| format!("line {i}\n")).collect();
        assert!(unified(&old, &old).is_none());
        let new = old
            .replace("line 10\n", "line ten\n")
            .replace("line 30\n", "");
        let diff = unified(&old, &new).unwrap();
        assert_eq!((diff.added, diff.removed), (1, 2));
        assert_eq!(
            diff.text,
            "@@ -7,7 +7,7 @@\n line 7\n line 8\n line 9\n-line 10\n+line ten\n line 11\n line 12\n line 13\n@@ -27,7 +27,6 @@\n line 27\n line 28\n line 29\n-line 30\n line 31\n line 32\n line 33\n"
        );
        let made = unified("", "a\nb").unwrap();
        assert_eq!(
            made.text,
            "@@ -0,0 +1,2 @@\n+a\n+b\n\\ No newline at end of file\n"
        );
        let endings = unified("a\r\nb\r\n", "a\nb\n").unwrap();
        assert!(endings.text.contains("line endings"));
    }

    #[test]
    fn a_text_changed_throughout_is_shown_as_replaced() {
        let old: String = (0..3000).map(|i| format!("old {i}\n")).collect();
        let new: String = (0..3000).map(|i| format!("new {i}\n")).collect();
        let (left, right, edits) = rebuilt(&old, &new);
        assert_eq!((left, right, edits), (old, new, 6000));
    }
}

//! Nearest-command suggestions for unknown commands.

/// A command the user could have meant, from the CLI's own registered command
/// set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandCandidate {
    /// What the user would type: the command's name or one of its aliases.
    pub token: String,
    /// The dotted `cli.command.name` it resolves to, such as `deploy.push`.
    pub name: String,
}

impl CommandCandidate {
    /// Builds a candidate.
    pub fn new(token: impl Into<String>, name: impl Into<String>) -> Self {
        CommandCandidate { token: token.into(), name: name.into() }
    }
}

/// Typed text longer than this is never a typo of a command, and is not
/// compared at all, which also bounds the work done on arbitrary input.
const MAX_TYPED_LENGTH: usize = 64;

/// The server's `max_length` for `cli.command.suggestion`.
const MAX_SUGGESTION_LENGTH: usize = 128;

/// Optimal string alignment distance between `a` and `b` (insertions,
/// deletions, substitutions and adjacent transpositions each cost 1), or
/// `max + 1` as soon as it is certain to exceed `max`.
fn edit_distance(a: &[char], b: &[char], max: usize) -> usize {
    if a.len().abs_diff(b.len()) > max {
        return max + 1;
    }
    let cols = b.len() + 1;
    let mut prev_prev: Vec<usize> = Vec::new();
    let mut prev: Vec<usize> = (0..cols).collect();
    for i in 1..=a.len() {
        let mut row = vec![i];
        let mut row_min = i;
        for j in 1..cols {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut d = (prev[j] + 1).min(row[j - 1] + 1).min(prev[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d = d.min(prev_prev[j - 2] + 1);
            }
            row.push(d);
            row_min = row_min.min(d);
        }
        if row_min > max {
            return max + 1;
        }
        prev_prev = prev;
        prev = row;
    }
    prev[cols - 1]
}

/// Finds the command the user most likely meant by `typed`, which is
/// arbitrary user input: it may be a typo, but also a pasted token, a path or
/// a sentence. The result is always the `name` of one of `candidates`, taken
/// from the CLI's own command set, and never `typed` or any part of it.
///
/// Returns `None` when no candidate is close enough: within an edit distance
/// of 2 (1 for a typed word of up to 3 characters, and always less than its
/// length), compared case-insensitively. A candidate is never chosen because
/// it contains, or is contained in, the input. The closest candidate wins,
/// the first one listed on a tie.
pub fn nearest_command<'a>(typed: &str, candidates: impl IntoIterator<Item = &'a CommandCandidate>) -> Option<&'a str> {
    let input: Vec<char> = typed.to_lowercase().chars().collect();
    if input.is_empty() || typed.chars().count() > MAX_TYPED_LENGTH {
        return None;
    }
    let max = (if input.len() <= 3 { 1 } else { 2 }).min(input.len() - 1);
    let mut best: Option<&str> = None;
    let mut best_distance = max + 1;
    for c in candidates {
        if c.name.is_empty() || c.name.len() > MAX_SUGGESTION_LENGTH {
            continue;
        }
        let token: Vec<char> = c.token.to_lowercase().chars().collect();
        let d = edit_distance(&input, &token, max);
        if d < best_distance {
            best = Some(c.name.as_str());
            best_distance = d;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cands(names: &[&str]) -> Vec<CommandCandidate> {
        names.iter().map(|n| CommandCandidate::new(*n, *n)).collect()
    }

    #[test]
    fn suggests_close_typos() {
        let c = cands(&["deploy", "destroy", "status"]);
        assert_eq!(nearest_command("deploi", &c), Some("deploy"));
        assert_eq!(nearest_command("stauts", &c), Some("status"), "transposition costs 1");
        assert_eq!(nearest_command("DEPLOY", &c), Some("deploy"), "case-insensitive");
    }

    #[test]
    fn nothing_close_enough() {
        let c = cands(&["deploy", "status"]);
        assert_eq!(nearest_command("zzzzzz", &c), None);
        assert_eq!(nearest_command("", &c), None);
    }

    #[test]
    fn prefix_or_substring_is_not_a_match() {
        let c = cands(&["deploy"]);
        assert_eq!(nearest_command("dep", &c), None);
        assert_eq!(nearest_command("redeploy-all-the-things", &c), None);
    }

    #[test]
    fn short_words_allow_one_edit() {
        let c = cands(&["ls", "rm", "add"]);
        assert_eq!(nearest_command("ad", &c), Some("add"));
        // distance 2 from "add" but typed is 3 chars: only 1 allowed.
        assert_eq!(nearest_command("xyz", &c), None);
        // A one-letter word has no edit budget at all.
        assert_eq!(nearest_command("l", &c), None);
    }

    #[test]
    fn result_is_always_a_registered_name_never_the_input() {
        let c = vec![CommandCandidate::new("rm", "remove")];
        assert_eq!(nearest_command("rn", &c), Some("remove"));
    }

    #[test]
    fn long_input_is_ignored() {
        let c = cands(&["deploy"]);
        assert_eq!(nearest_command(&"deploy".repeat(20), &c), None);
    }

    #[test]
    fn first_wins_ties() {
        let c = cands(&["fooa", "foob"]);
        assert_eq!(nearest_command("fooc", &c), Some("fooa"));
    }
}

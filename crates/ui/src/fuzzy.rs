//! Small subsequence matcher for the command palette and file finder.
//!
//! Scores reward consecutive matches and matches at word starts, and prefer
//! shorter candidates. Good enough for a few thousand items per keystroke.

/// Score `candidate` against `query` (case-insensitive). `None` if `query`
/// isn't a subsequence. Also returns the matched char positions for highlighting.
pub fn score(query: &str, candidate: &str) -> Option<(i32, Vec<usize>)> {
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    let q: Vec<char> = query
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| !c.is_whitespace())
        .collect();
    let chars: Vec<char> = candidate.chars().collect();
    let mut positions = Vec::with_capacity(q.len());
    let mut score = 0i32;
    let mut qi = 0;
    let mut prev_match: Option<usize> = None;
    for (i, &c) in chars.iter().enumerate() {
        if qi == q.len() {
            break;
        }
        if c.to_lowercase().eq(std::iter::once(q[qi])) {
            let word_start = i == 0
                || matches!(chars[i - 1], ' ' | '_' | '-' | ':' | '/' | '.')
                || (chars[i - 1].is_lowercase() && c.is_uppercase());
            score += 1;
            if word_start {
                score += 8;
            }
            if prev_match == Some(i.wrapping_sub(1)) {
                score += 5;
            }
            prev_match = Some(i);
            positions.push(i);
            qi += 1;
        }
    }
    if qi < q.len() {
        return None;
    }
    score -= (chars.len() as i32) / 8;
    Some((score, positions))
}

#[cfg(test)]
mod tests {
    use super::score;

    #[test]
    fn subsequence_required() {
        assert!(score("tsb", "Toggle Sidebar").is_some());
        assert!(score("xyz", "Toggle Sidebar").is_none());
    }

    #[test]
    fn word_starts_rank_higher() {
        let a = score("ts", "Toggle Sidebar").unwrap().0;
        let b = score("ts", "Settings").unwrap().0;
        assert!(a > b, "{a} <= {b}");
    }

    #[test]
    fn positions_are_char_indices() {
        assert_eq!(score("ob", "Open Browser").unwrap().1, vec![0, 5]);
    }
}

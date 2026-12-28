//! What a misspelt key or value was meant to be.

/// [`closest`], each quoted as a TOML string - what a "replace with" fix
/// writes.
pub fn quoted_closest(written: &str, names: &[&str]) -> Vec<String> {
    closest(written, names)
        .into_iter()
        .map(|c| format!("\"{c}\""))
        .collect()
}

/// Up to three of `names` closest to `written` by edit distance, within a
/// threshold that grows with the name's length; nearest first.
pub fn closest(written: &str, names: &[&str]) -> Vec<String> {
    let lower = written.to_lowercase();
    let threshold = match lower.chars().count() {
        0..=3 => 1,
        4..=8 => 2,
        _ => 3,
    };
    let mut scored: Vec<(usize, &str)> = names
        .iter()
        .map(|n| (distance(&lower, &n.to_lowercase()), *n))
        .filter(|(d, _)| *d <= threshold)
        .collect();
    scored.sort();
    scored
        .into_iter()
        .take(3)
        .map(|(_, n)| n.to_string())
        .collect()
}

/// Optimal string alignment distance: insertions, deletions, substitutions
/// and adjacent transpositions each cost one.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closest_has_a_threshold() {
        assert_eq!(closest("mdoe", &["mode", "out"]), vec!["mode"]);
        assert_eq!(
            closest("completely", &["mode", "out"]),
            Vec::<String>::new()
        );
        assert_eq!(distance("flaten", "flatten"), 1);
    }
}

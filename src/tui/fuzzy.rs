//! Tiny subsequence fuzzy matcher. Indices are char positions, for highlighting.

fn lc(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn points(t: &[char], m: &[usize]) -> i32 {
    let mut s = -(m[0] as i32);

    for (k, &j) in m.iter().enumerate() {
        s += 10;
        if k > 0 && j == m[k - 1] + 1 {
            s += 15;
        }
        if j == 0 || !t[j - 1].is_alphanumeric() {
            s += 10;
        }
    }

    s
}

/// Best score + matched indices of `q` as a subsequence of `t`.
pub fn score(q: &str, t: &str) -> Option<(i32, Vec<usize>)> {
    let q: Vec<char> = q.chars().map(lc).collect();
    if q.is_empty() {
        return Some((0, vec![]));
    }

    let t: Vec<char> = t.chars().take(128).collect(); // bounds the work per candidate
    let tl: Vec<char> = t.iter().map(|&c| lc(c)).collect();
    let mut best: Option<(i32, Vec<usize>)> = None;

    for s in 0..tl.len() {
        if tl[s] != q[0] {
            continue;
        }

        let mut m = vec![s];
        let mut i = s + 1;
        for &c in &q[1..] {
            while i < tl.len() && tl[i] != c {
                i += 1;
            }
            if i >= tl.len() {
                break;
            }
            m.push(i);
            i += 1;
        }

        // greedy failed from here, so it fails from every later start too
        if m.len() < q.len() {
            return best;
        }

        let sc = points(&t, &m);
        if best.as_ref().is_none_or(|b| sc > b.0) {
            best = Some((sc, m));
        }
    }

    best
}

/// Every whitespace term must match some field; returns total score + per-field indices.
pub fn filter(q: &str, fields: &[String]) -> Option<(i32, Vec<Vec<usize>>)> {
    let mut m = vec![Vec::new(); fields.len()];
    let mut total = 0;

    for term in q.split_whitespace() {
        let mut best: Option<(i32, usize, Vec<usize>)> = None;

        for (f, text) in fields.iter().enumerate() {
            if let Some((s, idx)) = score(term, text) {
                let s = s + if f == 0 { 3 } else { 0 };
                if best.as_ref().is_none_or(|b| s > b.0) {
                    best = Some((s, f, idx));
                }
            }
        }

        let (s, f, idx) = best?;
        total += s;
        m[f].extend(idx);
    }

    Some((total, m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsequence() {
        assert_eq!(score("abc", "a-b-c").unwrap().1, vec![0, 2, 4]);
        assert!(score("abd", "abc").is_none());
        assert!(score("ABC", "xabc").is_some());
    }

    #[test]
    fn prefers_contiguous_and_boundaries() {
        let a = score("web", "web-1").unwrap().0;
        let b = score("web", "w-e-b").unwrap().0;
        assert!(a > b);
        assert_eq!(score("ob", "xxobxxob").unwrap().1[0], 2);
    }

    #[test]
    fn terms_span_fields() {
        let f = vec!["api-prod".to_string(), "us-east1-b".to_string()];
        let (_, m) = filter("api east", &f).unwrap();
        assert_eq!(m[0], vec![0, 1, 2]);
        assert_eq!(m[1].len(), 4);
        assert!(filter("api zzz", &f).is_none());
        assert!(filter("", &f).is_some());
    }
}

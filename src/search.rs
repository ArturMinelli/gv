//! Tiny subsequence fuzzy matcher. Indices are char positions, for highlighting.
//!
//! Also the pure VM filter used by `tui` and `agent`: [`rows`] makes the searchable fields, [`matches()`] ranks them.

use crate::model::Instance;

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

/// Searchable fields per VM: name, zone, external ip (the order `filter` scores them in).
pub fn rows(vms: &[Instance]) -> Vec<Vec<String>> {
    let ip = |i: &Instance| i.ip.clone().unwrap_or_default();
    vms.iter()
        .map(|i| vec![i.name.clone(), i.zone.clone(), ip(i)])
        .collect()
}

/// Instances matching `q`, best score first; ties keep their original order.
pub fn matches(vms: &[Instance], q: &str) -> Vec<Instance> {
    let mut v: Vec<(i32, usize)> = rows(vms)
        .iter()
        .enumerate()
        .filter_map(|(i, r)| filter(q, r).map(|(s, _)| (s, i)))
        .collect();

    v.sort_by_key(|(s, _)| -s);
    v.into_iter().map(|(_, i)| vms[i].clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vm(name: &str) -> Instance {
        Instance {
            name: name.into(),
            zone: "us-east1-b".into(),
            status: "RUNNING".into(),
            ip: None,
            internal_ip: None,
            machine_type: "e2-medium".into(),
        }
    }

    #[test]
    fn matches_ranks_and_filters() {
        let vms = vec![vm("api-prod"), vm("web-1"), vm("db-prod")];
        let names: Vec<_> = matches(&vms, "prod").into_iter().map(|v| v.name).collect();
        // db-prod scores 67 and api-prod 66: an earlier match start costs a point
        assert_eq!(names, vec!["db-prod", "api-prod"]);
        let all: Vec<_> = matches(&vms, "").into_iter().map(|v| v.name).collect();
        assert_eq!(all, vec!["api-prod", "web-1", "db-prod"]);
    }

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

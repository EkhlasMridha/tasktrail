//! Percentiles and friends for the report.

/// The `p` percentile (0 to 1) by nearest rank; `None` for no values.
pub fn pct(values: &[f64], p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let rank = ((v.len() as f64) * p).ceil().max(1.0) as usize - 1;
    Some(v[rank.min(v.len() - 1)])
}

pub fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

pub fn max(values: &[f64]) -> Option<f64> {
    values.iter().copied().fold(None, |m, x| Some(m.map_or(x, |m: f64| m.max(x))))
}

pub fn min(values: &[f64]) -> Option<f64> {
    values.iter().copied().fold(None, |m, x| Some(m.map_or(x, |m: f64| m.min(x))))
}

/// The middle value.
pub fn median(values: &[f64]) -> Option<f64> {
    pct(values, 0.5)
}

/// A one-line chart of `values` (▁ to █), at most `width` wide.
pub fn spark(values: &[f64], width: usize) -> String {
    if values.is_empty() {
        return String::new();
    }
    let bars = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let step = (values.len() as f64 / width as f64).max(1.0);
    let mut points = Vec::new();
    let mut i = 0.0;
    while (i as usize) < values.len() {
        let a = i as usize;
        let b = ((i + step) as usize).min(values.len()).max(a + 1);
        points.push(values[a..b].iter().copied().fold(f64::MIN, f64::max));
        i += step;
    }
    let hi = points.iter().copied().fold(f64::MIN, f64::max);
    let lo = points.iter().copied().fold(f64::MAX, f64::min).min(0.0);
    points
        .iter()
        .map(|&v| {
            let k = if hi > lo { ((v - lo) / (hi - lo) * 7.0).round() as usize } else { 0 };
            bars[k.min(7)]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_by_nearest_rank() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(pct(&v, 0.95), Some(95.0));
        assert_eq!(pct(&v, 0.5), Some(50.0));
        assert_eq!(pct(&v, 1.0), Some(100.0));
        assert_eq!(pct(&[], 0.5), None);
        assert_eq!(spark(&[0.0, 1.0], 10).chars().count(), 2);
    }
}

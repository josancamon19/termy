//! One report format for local measurements and the release summary.
pub fn report(label: &str, values: &[f64]) -> f64 {
    assert!(!values.is_empty());
    let mut ordered = values.to_vec();
    ordered.sort_by(f64::total_cmp);
    let n = ordered.len();
    let median = (ordered[(n - 1) / 2] + ordered[n / 2]) / 2.;
    let percentile = |p: usize| ordered[(n * p).div_ceil(100) - 1];
    eprintln!(
        "PERF|{label}|{n}|{median:.3}|{:.3}|{:.3}|{:.3}",
        percentile(95),
        percentile(99),
        ordered[n - 1]
    );
    median
}

//! Pure formatting helpers. Nothing here touches the network, disk or database.

use std::io::IsTerminal;

use console::Term;
use falsify_core::Params;
use rust_decimal::Decimal;

use crate::style;

/// Decides colour once, at start-up. Asking the console crate whether the terminal handles
/// colour also switches on ANSI processing in Windows consoles.
pub fn init_color() {
    let no_color = std::env::var_os("NO_COLOR").is_some();
    let out = should_color(std::io::stdout().is_terminal(), no_color, Term::stdout().features().colors_supported());
    let err = should_color(std::io::stderr().is_terminal(), no_color, Term::stderr().features().colors_supported());
    style::set_color(out);
    console::set_colors_enabled(out);
    console::set_colors_enabled_stderr(err);
}

pub fn should_color(is_tty: bool, no_color: bool, terminal_understands_ansi: bool) -> bool {
    is_tty && !no_color && terminal_understands_ansi
}

pub fn green(s: &str) -> String {
    style::good(s)
}

pub fn red(s: &str) -> String {
    style::bad(s)
}

pub fn dim(s: &str) -> String {
    style::dim(s)
}

/// Green when the number is good (positive), red when bad (negative), plain at zero or NaN.
pub fn by_sign(text: String, value: f64) -> String {
    if value > 0.0 {
        green(&text)
    } else if value < 0.0 {
        red(&text)
    } else {
        text
    }
}

pub fn print_next(command: &str) {
    println!("{}", dim(&format!("next: {command}")));
}

// ---- numbers ----

fn group_digits(digits: &str) -> String {
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// 8760 -> "8,760".
pub fn count(n: usize) -> String {
    group_digits(&n.to_string())
}

/// A fraction as a signed percent with one decimal: 0.342 -> "+34.2%".
pub fn pct(x: f64) -> String {
    if !x.is_finite() {
        return "n/a".into();
    }
    let v = (x * 1000.0).round() / 10.0;
    if v == 0.0 { "0.0%".into() } else { format!("{v:+.1}%") }
}

/// A fraction as a whole percent, no sign: 0.62 -> "62%".
pub fn pct0(x: f64) -> String {
    if x.is_finite() { format!("{:.0}%", x * 100.0) } else { "n/a".into() }
}

pub fn num(x: f64, decimals: usize) -> String {
    if x.is_finite() { format!("{x:.decimals$}") } else { "n/a".into() }
}

/// 12345.6 -> "12,345.60".
pub fn money(x: f64) -> String {
    if !x.is_finite() {
        return "n/a".into();
    }
    let s = format!("{:.2}", x.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let sign = if x < 0.0 && s != "0.00" { "-" } else { "" };
    format!("{sign}{}.{frac}", group_digits(int))
}

/// A fraction as a percent with one decimal, no sign: 0.931 -> "93.1%".
pub fn share(x: f64) -> String {
    if x.is_finite() { format!("{:.1}%", x * 100.0) } else { "n/a".into() }
}

/// A signed whole number of basis points with separators: -1030.4 -> "-1,030", 12.0 -> "+12".
pub fn bps_signed(x: f64) -> String {
    if !x.is_finite() {
        return "n/a".into();
    }
    let r = x.round();
    let sign = if r < 0.0 { "-" } else { "+" };
    format!("{sign}{}", group_digits(&format!("{:.0}", r.abs())))
}

fn group_decimal(d: &Decimal, decimals: u32) -> String {
    let r = d.round_dp(decimals);
    let text = format!("{:.*}", decimals as usize, r.abs());
    let (int, frac) = text.split_once('.').map_or((text.as_str(), None), |(i, f)| (i, Some(f)));
    let sign = if r.is_sign_negative() && !r.is_zero() { "-" } else { "" };
    match frac {
        Some(f) => format!("{sign}{}.{f}", group_digits(int)),
        None => format!("{sign}{}", group_digits(int)),
    }
}

/// Money without going through a float: 1234567.891 -> "1,234,567.89".
pub fn money_dec(d: &Decimal) -> String {
    group_decimal(d, 2)
}

/// A price with enough decimals to be useful: 65012.4 -> "65,012.40", 0.1234 -> "0.123400".
pub fn price_dec(d: &Decimal) -> String {
    let decimals = if d.abs() >= Decimal::from(100) { 2 } else if d.abs() >= Decimal::ONE { 4 } else { 6 };
    group_decimal(d, decimals)
}

/// One pass/fail line: "ok  name" or "x   name  detail".
pub fn gate_line(name: &str, pass: bool, detail: &str) -> String {
    let mark = if pass { format!("{}  ", green("ok")) } else { format!("{}   ", red("x")) };
    if detail.is_empty() { format!("{mark}{name}") } else { format!("{mark}{name}  {}", dim(detail)) }
}

/// Gate lines under a "gates" label, continuation lines lined up under the first.
pub fn gates_block(gates: &[(&str, bool, &str)]) -> Vec<String> {
    gates
        .iter()
        .enumerate()
        .map(|(i, (name, pass, detail))| {
            let label = if i == 0 { "gates" } else { "" };
            format!("{}{}", pad_right(label, 7), gate_line(name, *pass, detail))
        })
        .collect()
}

/// "fast=20 slow=100"
pub fn pairs<'a>(items: impl Iterator<Item = (&'a str, f64)>) -> String {
    items.map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
}

pub fn params_line(p: &Params) -> String {
    pairs(p.iter().map(|(k, v)| (k.as_str(), *v)))
}

const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// A one-line chart, about `width` characters, by averaging buckets when there are more points.
pub fn sparkline(values: &[f64], width: usize) -> String {
    let vals: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if vals.is_empty() || width == 0 {
        return String::new();
    }
    let points: Vec<f64> = if vals.len() <= width {
        vals
    } else {
        (0..width)
            .map(|i| {
                let (a, b) = (i * vals.len() / width, (i + 1) * vals.len() / width);
                vals[a..b].iter().sum::<f64>() / (b - a) as f64
            })
            .collect()
    };
    let lo = points.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = points.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    points
        .iter()
        .map(|v| {
            if hi - lo < f64::EPSILON {
                BLOCKS[3]
            } else {
                BLOCKS[(((v - lo) / (hi - lo)) * 7.0).round() as usize]
            }
        })
        .collect()
}

// ---- layout ----

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Align {
    Left,
    Right,
}

/// Length on screen: colour codes do not count.
pub fn visible_len(s: &str) -> usize {
    let mut n = 0;
    let mut in_escape = false;
    for c in s.chars() {
        match (in_escape, c) {
            (true, 'm') => in_escape = false,
            (true, _) => {}
            (false, '\x1b') => in_escape = true,
            (false, _) => n += 1,
        }
    }
    n
}

pub fn pad_right(s: &str, width: usize) -> String {
    format!("{s}{}", " ".repeat(width.saturating_sub(visible_len(s))))
}

pub fn pad_left(s: &str, width: usize) -> String {
    format!("{}{s}", " ".repeat(width.saturating_sub(visible_len(s))))
}

/// Aligned columns. The first `aligns.len()` cells of each row set the column widths;
/// any extra cells in a row are free text appended after them.
pub fn grid(rows: &[Vec<String>], aligns: &[Align], gap: usize) -> Vec<String> {
    let mut widths = vec![0; aligns.len()];
    for row in rows {
        for (i, cell) in row.iter().take(aligns.len()).enumerate() {
            widths[i] = widths[i].max(visible_len(cell));
        }
    }
    rows.iter()
        .map(|row| {
            let mut line = String::new();
            for (i, cell) in row.iter().enumerate() {
                if i > 0 {
                    line.push_str(&" ".repeat(gap));
                }
                match aligns.get(i) {
                    Some(Align::Right) => line.push_str(&pad_left(cell, widths[i])),
                    Some(Align::Left) => line.push_str(&pad_right(cell, widths[i])),
                    None => line.push_str(cell),
                }
            }
            line.trim_end().to_string()
        })
        .collect()
}

/// Wraps `text` to `width` columns.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// `prefix` then wrapped text; continuation lines line up under the first word.
pub fn hanging(prefix: &str, text: &str, width: usize) -> Vec<String> {
    let indent = " ".repeat(visible_len(prefix));
    let body = wrap(text, width.saturating_sub(indent.len()).max(1));
    if body.is_empty() {
        return vec![prefix.trim_end().to_string()];
    }
    body.into_iter()
        .enumerate()
        .map(|(i, l)| if i == 0 { format!("{prefix}{l}") } else { format!("{indent}{l}") })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_get_separators() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(8760), "8,760");
        assert_eq!(count(1_234_567), "1,234,567");
    }

    #[test]
    fn percent_has_sign_and_one_decimal() {
        assert_eq!(pct(0.342), "+34.2%");
        assert_eq!(pct(-0.187), "-18.7%");
        assert_eq!(pct(0.0), "0.0%");
        assert_eq!(pct(-0.00001), "0.0%");
        assert_eq!(pct(f64::NAN), "n/a");
        assert_eq!(pct0(0.62), "62%");
    }

    #[test]
    fn money_has_two_decimals_and_separators() {
        assert_eq!(money(12345.6), "12,345.60");
        assert_eq!(money(-1234.5), "-1,234.50");
        assert_eq!(money(-0.001), "0.00");
        assert_eq!(money(10_000.0), "10,000.00");
    }

    #[test]
    fn numbers_handle_non_finite() {
        assert_eq!(num(1.2149, 2), "1.21");
        assert_eq!(num(f64::INFINITY, 1), "n/a");
    }

    #[test]
    fn pairs_print_whole_numbers_without_a_dot() {
        let p = Params::new().with("fast", 20.0).with("slow", 100.0).with("k", 0.5);
        assert_eq!(params_line(&p), "fast=20 k=0.5 slow=100");
    }

    #[test]
    fn sparkline_rises_and_falls() {
        assert_eq!(sparkline(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0], 8), "▁▂▃▄▅▆▇█");
        assert_eq!(sparkline(&[3.0, 1.0], 8), "█▁");
    }

    #[test]
    fn sparkline_downsamples_and_survives_edge_cases() {
        let long: Vec<f64> = (0..1000).map(f64::from).collect();
        let s = sparkline(&long, 40);
        assert_eq!(s.chars().count(), 40);
        assert!(s.starts_with('▁') && s.ends_with('█'));
        assert_eq!(sparkline(&[], 40), "");
        assert_eq!(sparkline(&[5.0, 5.0, 5.0], 40), "▄▄▄");
        assert_eq!(sparkline(&[1.0, f64::NAN, 2.0], 40).chars().count(), 2);
    }

    #[test]
    fn visible_len_ignores_colour() {
        assert_eq!(visible_len("\x1b[32m+1.0%\x1b[0m"), 5);
        assert_eq!(pad_left("\x1b[32m+1%\x1b[0m", 5), "  \x1b[32m+1%\x1b[0m");
        assert_eq!(pad_right("ab", 4), "ab  ");
        assert_eq!(pad_right("abcdef", 4), "abcdef");
    }

    #[test]
    fn colour_rules() {
        assert!(should_color(true, false, true));
        assert!(!should_color(false, false, true));
        assert!(!should_color(true, true, true));
        assert!(!should_color(true, false, false));
        // colour is off in tests, so painting is the identity
        assert_eq!(by_sign("+1%".into(), 1.0), "+1%");
    }

    #[test]
    fn grid_aligns_columns_and_trims() {
        let rows = vec![
            vec!["return".to_string(), "+34.2%".to_string(), "buy & hold".to_string(), "+18.0%".to_string()],
            vec!["max drawdown".to_string(), "-8%".to_string(), "exposure".to_string(), "62%".to_string(), "tail".to_string()],
        ];
        let lines = grid(&rows, &[Align::Left, Align::Right, Align::Left, Align::Right], 2);
        assert_eq!(lines[0], "return        +34.2%  buy & hold  +18.0%");
        assert_eq!(lines[1], "max drawdown     -8%  exposure       62%  tail");
    }

    #[test]
    fn wrap_breaks_on_words() {
        assert_eq!(wrap("aaa bbb ccc", 7), vec!["aaa bbb", "ccc"]);
        assert_eq!(wrap("toolongword x", 4), vec!["toolongword", "x"]);
        assert!(wrap("   ", 10).is_empty());
    }

    #[test]
    fn hanging_indents_continuations() {
        assert_eq!(hanging("why: ", "aaa bbb ccc", 11), vec!["why: aaa", "     bbb", "     ccc"]);
        assert_eq!(hanging("fix: ", "", 20), vec!["fix:"]);
    }

    #[test]
    fn shares_and_signed_bps() {
        assert_eq!(share(0.931), "93.1%");
        assert_eq!(share(1.0), "100.0%");
        assert_eq!(share(f64::NAN), "n/a");
        assert_eq!(bps_signed(-1030.4), "-1,030");
        assert_eq!(bps_signed(12.0), "+12");
        assert_eq!(bps_signed(-0.2), "+0");
        assert_eq!(bps_signed(f64::INFINITY), "n/a");
    }

    #[test]
    fn decimals_stay_decimals() {
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        assert_eq!(money_dec(&d("1234567.891")), "1,234,567.89");
        assert_eq!(money_dec(&d("5")), "5.00");
        assert_eq!(money_dec(&d("-1234.5")), "-1,234.50");
        assert_eq!(money_dec(&d("-0.001")), "0.00");
        assert_eq!(price_dec(&d("65012.4")), "65,012.40");
        assert_eq!(price_dec(&d("2.5")), "2.5000");
        assert_eq!(price_dec(&d("0.1234")), "0.123400");
    }

    #[test]
    fn gates_line_up() {
        assert_eq!(gate_line("beats naive baseline", true, ""), "ok  beats naive baseline");
        assert_eq!(gate_line("high vol", false, "81.5%"), "x   high vol  81.5%");
        let block = gates_block(&[("a", true, ""), ("b", false, "9%")]);
        assert_eq!(block, vec!["gates  ok  a", "       x   b  9%"]);
    }
}

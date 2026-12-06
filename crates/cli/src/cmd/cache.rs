use falsify_data::Store;

use crate::error::Res;
use crate::mascot::{self, Mood};
use crate::range::fmt_date;
use crate::style;
use crate::ui::{self, Align};

pub fn run() -> Res<()> {
    let store = Store::open_default()?;
    let rows = store.summary()?;
    if rows.is_empty() {
        mascot::say(Mood::Idle, "Nothing cached yet. Try: falsify pull BTCUSDT");
        return Ok(());
    }
    let biggest = rows.iter().map(|r| r.4).max().unwrap_or(1).max(1) as f64;
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|(symbol, interval, first, last, n)| {
            vec![
                style::accent(symbol),
                interval.to_string(),
                format!("{} -> {}", fmt_date(*first), fmt_date(*last)),
                format!("{} candles", ui::count(*n as usize)),
                ui::dim(&style::bar(*n as f64 / biggest, 8)),
            ]
        })
        .collect();
    println!("{}", style::header(&format!("cached candles ({})", rows.len())));
    for line in ui::grid(&cells, &[Align::Left, Align::Left, Align::Left, Align::Right], 3) {
        println!("{}", style::truncate(&line, style::width()));
    }
    println!();
    ui::print_next(&format!("falsify backtest {} {}", super::example_strategy(), rows[0].0));
    Ok(())
}

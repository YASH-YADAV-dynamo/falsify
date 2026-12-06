use crate::error::Res;
use crate::ui::{self, Align};
use crate::style;

pub fn run() -> Res<()> {
    let all = falsify_strategies::all();
    let rows: Vec<Vec<String>> = all
        .iter()
        .map(|s| {
            let defaults = ui::pairs(s.defaults.iter().map(|(k, v)| (*k, *v)));
            vec![style::accent(s.name), defaults, ui::dim(s.about)]
        })
        .collect();
    println!("{}", style::header(&format!("strategies ({})", all.len())));
    for line in ui::grid(&rows, &[Align::Left, Align::Left], 3) {
        println!("{}", style::truncate(&line, style::width()));
    }
    println!();
    ui::print_next(&format!("falsify backtest {} BTCUSDT   (or: falsify new <name> to write your own)", super::example_strategy()));
    Ok(())
}

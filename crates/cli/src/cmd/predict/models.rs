//! `falsify predict models`: the registered mark models and how to add one.

use falsify_predict::models;

use crate::ui;

pub fn run() {
    for line in lines() {
        println!("{line}");
    }
}

fn lines() -> Vec<String> {
    let mut out = vec!["mark models".to_string(), String::new()];
    let width = models::all().iter().map(|m| m.name.len()).max().unwrap_or(0) + 3;
    for m in models::all() {
        let tag = if m.name == models::DEFAULT { "  (default)" } else { "" };
        out.push(format!("  {}{}{}", ui::pad_right(m.name, width), m.about, ui::dim(tag)));
    }
    out.push(String::new());
    out.push(ui::dim("add one: copy crates/predict/templates/mark_model.rs to crates/predict/src/models/<name>.rs (see docs/writing-a-predictor.md)"));
    out.push(ui::dim("compare: falsify predict mark BTCUSDT --model all   (add --nowcast if you run your own index feed)"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_every_model_and_marks_the_default() {
        let out = lines();
        for m in models::all() {
            assert!(out.iter().any(|l| l.contains(m.name) && l.contains(m.about)), "{}", m.name);
        }
        assert!(out.iter().any(|l| l.contains(models::DEFAULT) && l.contains("(default)")));
    }
}

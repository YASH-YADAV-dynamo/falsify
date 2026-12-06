//! Ridge regression on standardised features, solved with the normal equations.

use crate::mark::features::{Features, N_FEATURES};

const LAMBDA_GRID: [f64; 6] = [0.001, 0.01, 0.1, 1.0, 10.0, 100.0];
const DEFAULT_LAMBDA: f64 = 1.0;
const MIN_COLUMN_STD: f64 = 1e-12;

/// One training row: the bar it was observed at, its features and the realised target.
pub struct Example {
    pub bar: usize,
    pub x: Features,
    pub y: f64,
}

#[derive(Debug, Clone)]
pub struct Ridge {
    mean: Features,
    inv_std: Features,
    y_mean: f64,
    weights: Features,
}

impl Ridge {
    /// Minimises mean squared error + lambda * |w|^2 on standardised features (intercept unpenalised).
    pub fn fit(examples: &[Example], lambda: f64) -> Option<Ridge> {
        if examples.len() < 2 {
            return None;
        }
        let n = examples.len() as f64;
        let mut mean = [0.0; N_FEATURES];
        for e in examples {
            for (m, x) in mean.iter_mut().zip(e.x) {
                *m += x / n;
            }
        }
        let mut inv_std = [0.0; N_FEATURES];
        for (j, slot) in inv_std.iter_mut().enumerate() {
            let var = examples.iter().map(|e| (e.x[j] - mean[j]).powi(2)).sum::<f64>() / n;
            // A constant column carries no information: zero it out instead of dividing by ~0.
            *slot = if var.sqrt() < MIN_COLUMN_STD { 0.0 } else { var.sqrt().recip() };
        }
        let y_mean = examples.iter().map(|e| e.y).sum::<f64>() / n;

        let mut gram = vec![vec![0.0; N_FEATURES]; N_FEATURES];
        let mut rhs = vec![0.0; N_FEATURES];
        for e in examples {
            let z = standardise(&e.x, &mean, &inv_std);
            for (a, row) in gram.iter_mut().enumerate() {
                for (b, cell) in row.iter_mut().enumerate() {
                    *cell += z[a] * z[b] / n;
                }
                rhs[a] += z[a] * (e.y - y_mean) / n;
            }
        }
        for (d, row) in gram.iter_mut().enumerate() {
            row[d] += lambda;
        }
        let solution = solve(gram, rhs)?;
        let mut weights = [0.0; N_FEATURES];
        weights.copy_from_slice(&solution);
        Some(Ridge { mean, inv_std, y_mean, weights })
    }

    pub fn predict(&self, x: &Features) -> f64 {
        let z = standardise(x, &self.mean, &self.inv_std);
        self.y_mean + z.iter().zip(&self.weights).map(|(a, w)| a * w).sum::<f64>()
    }
}

fn standardise(x: &Features, mean: &Features, inv_std: &Features) -> Features {
    let mut z = [0.0; N_FEATURES];
    for j in 0..N_FEATURES {
        z[j] = (x[j] - mean[j]) * inv_std[j];
    }
    z
}

/// Picks lambda on the earliest data only: fit on the first 60% of `examples`, score the rest.
/// Validation rows start after the training targets are known, so nothing leaks.
pub fn choose_lambda(examples: &[Example], horizon: usize) -> f64 {
    let split = examples.len() * 6 / 10;
    let Some(last_train) = split.checked_sub(1).map(|i| &examples[i]) else {
        return DEFAULT_LAMBDA;
    };
    let (train, rest) = examples.split_at(split);
    let first_valid = last_train.bar + horizon;
    let validation: Vec<&Example> = rest.iter().filter(|e| e.bar >= first_valid).collect();
    if validation.is_empty() {
        return DEFAULT_LAMBDA;
    }
    let mut best = (f64::INFINITY, DEFAULT_LAMBDA);
    for lambda in LAMBDA_GRID {
        let Some(model) = Ridge::fit(train, lambda) else { continue };
        let mse = validation.iter().map(|e| (model.predict(&e.x) - e.y).powi(2)).sum::<f64>()
            / validation.len() as f64;
        if mse < best.0 {
            best = (mse, lambda);
        }
    }
    best.1
}

/// Solves `a * x = b` by Gauss-Jordan elimination with partial pivoting; None if singular.
pub fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    if a.len() != n || a.iter().any(|row| row.len() != n) {
        return None;
    }
    for col in 0..n {
        let pivot = (col..n).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        if a[pivot][col].abs() < 1e-14 {
            return None;
        }
        a.swap(col, pivot);
        b.swap(col, pivot);
        let scale = a[col][col];
        for cell in a[col].iter_mut() {
            *cell /= scale;
        }
        b[col] /= scale;
        for row in 0..n {
            if row == col {
                continue;
            }
            let factor = a[row][col];
            if factor == 0.0 {
                continue;
            }
            for c in 0..n {
                let pivot_cell = a[col][c];
                a[row][c] -= factor * pivot_cell;
            }
            b[row] -= factor * b[col];
        }
    }
    Some(b)
}

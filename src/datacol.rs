//! Which visibility column(s) to plot, following plotms's `datacolumn` options.

use anyhow::{Result, bail};
use rubbl_casatables::Complex;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Column {
    Data,
    Corrected,
    Model,
}

impl Column {
    pub const ALL: [Column; 3] = [Column::Data, Column::Corrected, Column::Model];

    pub fn ms_name(self) -> &'static str {
        match self {
            Column::Data => "DATA",
            Column::Corrected => "CORRECTED_DATA",
            Column::Model => "MODEL_DATA",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Column::Data => "data",
            Column::Corrected => "corrected",
            Column::Model => "model",
        }
    }
}

/// Canonical names of all supported data columns, in menu order.
pub const DATACOLUMN_NAMES: [&str; 11] = [
    "data", "corrected", "model", "corrected-model", "corrected-model_scalar", "data-model", "data-model_scalar",
    "corrected/model", "corrected/model_scalar", "data/model", "data/model_scalar",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Sub,
    Div,
}

/// A plain column, or two columns combined before (vector) or after (scalar)
/// the amp/phase/real/imag operation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DataColumn {
    Single(Column),
    Vector(Column, Op, Column),
    Scalar(Column, Op, Column),
}

impl DataColumn {
    pub fn parse(s: &str) -> Result<Self> {
        use Column::*;
        use DataColumn::*;
        use Op::*;
        Ok(match s.trim().to_lowercase().as_str() {
            "" | "data" => Single(Data),
            "corrected" => Single(Corrected),
            "model" => Single(Model),
            "corrected-model" | "corrected-model_vector" | "residual" => Vector(Corrected, Sub, Model),
            "corrected-model_scalar" => Scalar(Corrected, Sub, Model),
            "data-model" | "data-model_vector" => Vector(Data, Sub, Model),
            "data-model_scalar" => Scalar(Data, Sub, Model),
            "corrected/model" | "corrected/model_vector" => Vector(Corrected, Div, Model),
            "corrected/model_scalar" => Scalar(Corrected, Div, Model),
            "data/model" | "data/model_vector" => Vector(Data, Div, Model),
            "data/model_scalar" => Scalar(Data, Div, Model),
            "float" => bail!("datacolumn 'float' (FLOAT_DATA) is not supported yet"),
            other => bail!("unknown datacolumn '{other}'"),
        })
    }

    pub fn columns(self) -> Vec<Column> {
        match self {
            DataColumn::Single(a) => vec![a],
            DataColumn::Vector(a, _, b) | DataColumn::Scalar(a, _, b) => vec![a, b],
        }
    }

    /// Fall back from CORRECTED_DATA to DATA when it doesn't exist, as plotms
    /// does. MODEL_DATA must exist (plotms can generate it; we can't yet).
    pub fn resolve(self, has: impl Fn(&str) -> bool, warnings: &mut Vec<String>) -> Result<Self> {
        let fix = |c: Column, warnings: &mut Vec<String>| -> Result<Column> {
            if has(c.ms_name()) {
                Ok(c)
            } else if c == Column::Corrected && has("DATA") {
                warnings.push("CORRECTED_DATA does not exist; plotting DATA instead".into());
                Ok(Column::Data)
            } else {
                bail!("column {} does not exist in this MS", c.ms_name())
            }
        };
        Ok(match self {
            DataColumn::Single(a) => DataColumn::Single(fix(a, warnings)?),
            DataColumn::Vector(a, op, b) => DataColumn::Vector(fix(a, warnings)?, op, fix(b, warnings)?),
            DataColumn::Scalar(a, op, b) => DataColumn::Scalar(fix(a, warnings)?, op, fix(b, warnings)?),
        })
    }

    /// Suffix for axis labels, e.g. "corrected" -> "Amp:corrected". Empty for DATA.
    pub fn label(self) -> String {
        let op = |o: Op| if o == Op::Sub { "-" } else { "/" };
        match self {
            DataColumn::Single(Column::Data) => String::new(),
            DataColumn::Single(a) => a.short().into(),
            DataColumn::Vector(a, o, b) => format!("{}{}{}_vector", a.short(), op(o), b.short()),
            DataColumn::Scalar(a, o, b) => format!("{}{}{}_scalar", a.short(), op(o), b.short()),
        }
    }

    /// Like [`Self::eval`], for one averaged value per column (indexed by `Column as usize`).
    pub fn eval_c64(self, v: &[Complex<f64>; 3], f: impl Fn(Complex<f64>) -> f64) -> f64 {
        let get = |c: Column| v[c as usize];
        let combine = |x: f64, o: Op, y: f64| if o == Op::Sub { x - y } else { x / y };
        match self {
            DataColumn::Single(a) => f(get(a)),
            DataColumn::Vector(a, o, b) => f(if o == Op::Sub { get(a) - get(b) } else { get(a) / get(b) }),
            DataColumn::Scalar(a, o, b) => combine(f(get(a)), o, f(get(b))),
        }
    }

    /// Apply `f` (amp, phase, real or imag) to sample `i`, combining columns as needed.
    /// `vis` is indexed by `Column as usize`.
    #[inline]
    pub fn eval(self, vis: &[Vec<Complex<f32>>; 3], i: usize, f: impl Fn(Complex<f32>) -> f64) -> f64 {
        let get = |c: Column| vis[c as usize][i];
        let combine = |x: f64, o: Op, y: f64| if o == Op::Sub { x - y } else { x / y };
        match self {
            DataColumn::Single(a) => f(get(a)),
            DataColumn::Vector(a, o, b) => f(if o == Op::Sub { get(a) - get(b) } else { get(a) / get(b) }),
            DataColumn::Scalar(a, o, b) => combine(f(get(a)), o, f(get(b))),
        }
    }
}

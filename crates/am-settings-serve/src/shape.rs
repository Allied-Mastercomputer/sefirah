//! A setting's value between the file and the wire, held to the setting's shape.

use am_settings_api::{SettingChoice, SettingShape, SettingValue};
use toml::Value;

/// A value that is not of a setting's shape, with what the setting takes.
#[derive(Debug, thiserror::Error)]
#[error("it takes {0}")]
pub(crate) struct Misfit(String);

fn takes(what: impl Into<String>) -> Misfit {
    Misfit(what.into())
}

/// The value the file holds, when it is of `shape`.
pub(crate) fn read(shape: &SettingShape, value: &Value) -> Option<SettingValue> {
    let texts = || value.as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>();
    let found = match shape {
        SettingShape::Text | SettingShape::Path | SettingShape::Variable | SettingShape::OneOf { .. } => {
            SettingValue::Text { text: value.as_str()?.to_owned() }
        }
        SettingShape::Flag => SettingValue::Flag { on: value.as_bool()? },
        SettingShape::Whole { .. } => SettingValue::Whole { number: value.as_integer()? },
        SettingShape::Number { .. } => SettingValue::Number { number: float(value)? },
        SettingShape::List | SettingShape::SomeOf { .. } => SettingValue::List { items: texts()? },
    };
    write(shape, &found).ok().map(|_| found)
}

#[allow(clippy::cast_precision_loss, reason = "a whole number written for a measure, far below 2^52")]
fn float(value: &Value) -> Option<f64> {
    value.as_float().or_else(|| value.as_integer().map(|n| n as f64))
}

/// `value` as the file writes it, or what it should have been.
pub(crate) fn write(shape: &SettingShape, value: &SettingValue) -> Result<Value, Misfit> {
    match (shape, value) {
        (SettingShape::Text | SettingShape::Path, SettingValue::Text { text }) => Ok(text.as_str().into()),
        (SettingShape::Variable, SettingValue::Text { text }) if variable(text) => Ok(text.as_str().into()),
        (SettingShape::Variable, _) => Err(takes("the name of an environment variable")),
        (SettingShape::Flag, SettingValue::Flag { on }) => Ok((*on).into()),
        (SettingShape::Whole { min, max, .. }, SettingValue::Whole { number }) => {
            within(number, min.as_ref(), max.as_ref())?;
            Ok((*number).into())
        }
        (SettingShape::Number { min, max, .. }, SettingValue::Number { number }) if number.is_finite() => {
            within(number, min.as_ref(), max.as_ref())?;
            Ok((*number).into())
        }
        (SettingShape::List, SettingValue::List { items }) => Ok(items.clone().into()),
        (SettingShape::OneOf { choices }, SettingValue::Text { text }) if known(choices, text) => {
            Ok(text.as_str().into())
        }
        (SettingShape::SomeOf { choices }, SettingValue::List { items }) if items.iter().all(|i| known(choices, i)) => {
            Ok(items.clone().into())
        }
        (SettingShape::OneOf { choices }, _) => Err(takes(format!("one of {}", listed(choices)))),
        (SettingShape::SomeOf { choices }, _) => Err(takes(format!("a list with any of {}", listed(choices)))),
        (SettingShape::Text | SettingShape::Path, _) => Err(takes("a text")),
        (SettingShape::Flag, _) => Err(takes("yes or no")),
        (SettingShape::Whole { .. }, _) => Err(takes("a whole number")),
        (SettingShape::Number { .. }, _) => Err(takes("a number")),
        (SettingShape::List, _) => Err(takes("a list of texts")),
    }
}

fn within<T: PartialOrd + std::fmt::Display>(number: &T, min: Option<&T>, max: Option<&T>) -> Result<(), Misfit> {
    match (min, max) {
        (Some(min), _) if number < min => Err(takes(format!("at least {min}"))),
        (_, Some(max)) if number > max => Err(takes(format!("at most {max}"))),
        _ => Ok(()),
    }
}

/// A name a shell can set, so that a key pasted into the field is not written into a file.
fn variable(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn known(choices: &[SettingChoice], value: &str) -> bool {
    choices.iter().any(|c| c.value == value)
}

fn listed(choices: &[SettingChoice]) -> String {
    choices.iter().map(|c| c.value.as_str()).collect::<Vec<_>>().join(", ")
}

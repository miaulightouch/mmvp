//! Language of the messages the backend produces (errors, native dialog and window titles): English
//! or Traditional Chinese. The front end picks the language (src/i18n.js) and reports it at start; the
//! app keeps it in its managed state and passes it to whatever produces a message.

/// The GUI language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lang {
    pub zh: bool,
}

/// `tr!(lang, "English {x}", "中文 {x}", args…)`: the message in `lang`, formatted like `format!`.
macro_rules! tr {
    ($lang:expr, $en:literal, $zh:literal $(, $arg:expr)* $(,)?) => {
        if $lang.zh { format!($zh $(, $arg)*) } else { format!($en $(, $arg)*) }
    };
}

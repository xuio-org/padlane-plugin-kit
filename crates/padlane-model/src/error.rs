use std::fmt;

/// Why something was refused. The names on the wire are in the contract, section 5.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Code {
    BadJson,
    UnknownOp,
    UnknownInstance,
    UnknownName,
    BadArgs,
    Range,
    ReadOnly,
    Offline,
    Busy,
    TooLarge,
    Denied,
    Panic,
    /// The plugin's own code, without the `x_` in front.
    Own(String),
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Code::BadJson => "bad_json",
            Code::UnknownOp => "unknown_op",
            Code::UnknownInstance => "unknown_instance",
            Code::UnknownName => "unknown_name",
            Code::BadArgs => "bad_args",
            Code::Range => "range",
            Code::ReadOnly => "read_only",
            Code::Offline => "offline",
            Code::Busy => "busy",
            Code::TooLarge => "too_large",
            Code::Denied => "denied",
            Code::Panic => "panic",
            Code::Own(name) => return write!(f, "x_{name}"),
        })
    }
}

/// A refusal: a code for programs and a sentence for people.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginError {
    pub code: Code,
    pub msg: String,
}

impl PluginError {
    pub fn new(code: Code, msg: impl Into<String>) -> Self {
        PluginError { code, msg: msg.into() }
    }

    /// An error only this plugin knows. `own("empty", …)` arrives as `x_empty`.
    pub fn own(name: &str, msg: impl Into<String>) -> Self {
        Self::new(Code::Own(name.into()), msg)
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} ({})", self.msg, self.code)
    }
}

impl std::error::Error for PluginError {}

//! Option values shared by every platform (the command line is the same on Windows and Linux).

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum Priority {
    Idle,
    Below,
    Normal,
    Above,
    High,
    Realtime,
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum Show {
    Normal,
    Hidden,
    Min,
    Max,
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum Icon {
    None,
    #[value(alias = "information", alias = "asterisk")]
    Info,
    #[value(alias = "warn", alias = "exclamation")]
    Warning,
    #[value(alias = "hand", alias = "critical", alias = "stop")]
    Error,
    Question,
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum Buttons {
    Ok,
    #[value(alias = "okcancel")]
    OkCancel,
    #[value(alias = "yesno")]
    YesNo,
    #[value(alias = "yesnocancel")]
    YesNoCancel,
    #[value(alias = "retrycancel")]
    RetryCancel,
    #[value(alias = "abortretryignore")]
    AbortRetryIgnore,
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum SysSound {
    #[value(alias = "beep")]
    Default,
    #[value(alias = "asterisk", alias = "information")]
    Info,
    #[value(alias = "exclamation", alias = "warn")]
    Warning,
    #[value(alias = "hand", alias = "critical", alias = "stop")]
    Error,
    Question,
}

#[derive(Copy, Clone, PartialEq, Eq, clap::ValueEnum)]
pub enum Button {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

#[derive(Copy, Clone, PartialEq, Eq, clap::ValueEnum)]
pub enum Refresh {
    /// Environment variables (new PATH etc.) for programs started from Explorer
    Env,
    /// Group policy
    Policy,
    /// Regional settings
    Intl,
    /// Icons and file associations
    #[value(alias = "icons")]
    Shell,
    All,
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum RegType {
    #[value(alias = "string", alias = "reg_sz")]
    Sz,
    #[value(alias = "reg_expand_sz", alias = "expand_sz")]
    Expand,
    #[value(alias = "reg_dword", alias = "int", alias = "number")]
    Dword,
    #[value(alias = "reg_qword")]
    Qword,
    #[value(alias = "reg_multi_sz", alias = "multi_sz", alias = "list")]
    Multi,
    #[value(alias = "reg_binary", alias = "bin", alias = "hex")]
    Binary,
}

#[derive(Copy, Clone, clap::ValueEnum)]
pub enum Startup {
    #[value(alias = "automatic")]
    Auto,
    #[value(alias = "delayed-auto")]
    Delayed,
    #[value(alias = "demand")]
    Manual,
    #[value(alias = "off")]
    Disabled,
}

/// How a wallpaper fills the screen.
#[derive(Copy, Clone, Debug, PartialEq, Eq, clap::ValueEnum, Default)]
pub enum Fit {
    /// Cover the screen, cropping what doesn't fit
    #[default]
    Fill,
    /// Whole picture visible, bars where it doesn't fit
    Fit,
    Stretch,
    Center,
    Tile,
    /// One picture across all monitors (Windows)
    Span,
}

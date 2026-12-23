//! PAN-571: the typed commands of the plain front end.

/// One typed line, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlainCommand {
    /// `help` or `?`.
    Help,
    /// `list`.
    List,
    /// `needed`.
    Needed,
    /// `call N`.
    Call(usize),
    /// `call` with no number, or a number that does not parse.
    CallUsage,
    /// `cq`.
    Cq,
    /// `stop`: the TUI's `h` (abort the frame in flight).
    Stop,
    /// `estop`: the TUI's Shift+Q (emergency stop).
    EmergencyStop,
    /// `band X`, with the argument as typed (trimmed).
    Band(String),
    /// `band` with no argument.
    BandUsage,
    /// `status`.
    Status,
    /// `quiet`.
    Quiet,
    /// `all`.
    All,
    /// `quit`.
    Quit,
    /// An empty line.
    Empty,
    /// Anything else, with the first word as typed.
    Unknown(String),
}

/// Parse one typed line. Commands are matched after trimming and ASCII
/// lower-casing; `?` is the only alias (for `help`).
pub fn parse(line: &str) -> PlainCommand {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return PlainCommand::Empty;
    }
    let mut words = trimmed.split_whitespace();
    let first = words.next().unwrap_or_default();
    let rest: Vec<&str> = words.collect();
    let verb = first.to_ascii_lowercase();
    match (verb.as_str(), rest.as_slice()) {
        ("help" | "?", []) => PlainCommand::Help,
        ("list", []) => PlainCommand::List,
        ("needed", []) => PlainCommand::Needed,
        ("call", [n]) => match n.parse::<usize>() {
            Ok(n) => PlainCommand::Call(n),
            Err(_) => PlainCommand::CallUsage,
        },
        ("call", _) => PlainCommand::CallUsage,
        ("cq", []) => PlainCommand::Cq,
        ("stop", []) => PlainCommand::Stop,
        ("estop", []) => PlainCommand::EmergencyStop,
        ("band", [b]) => PlainCommand::Band((*b).to_string()),
        ("band", _) => PlainCommand::BandUsage,
        ("status", []) => PlainCommand::Status,
        ("quiet", []) => PlainCommand::Quiet,
        ("all", []) => PlainCommand::All,
        ("quit", []) => PlainCommand::Quit,
        _ => PlainCommand::Unknown(trimmed.to_string()),
    }
}

/// The band names to try for a typed band argument: `20m`, `20M` and `20`
/// all find the configured `20M`.
pub fn band_candidates(arg: &str) -> Vec<String> {
    let a = arg.trim();
    let mut out = vec![a.to_string()];
    let lower = a.to_ascii_lowercase();
    if !lower.ends_with('m') {
        out.push(format!("{a}m"));
    }
    out
}

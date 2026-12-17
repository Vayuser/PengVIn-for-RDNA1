use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingPackages {
    pub message: String,
    pub names: String,
    pub command: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    Config(String),
    Tool(String),
    Driver(String),
    Game(String),
    Locked(String),
    Requirement(String),
    Packages(Box<MissingPackages>),
    Fetch(String),
    Source(String),
    Build(String),
}

impl Failure {
    pub fn code(&self) -> u8 {
        match self {
            Self::Config(_) => 2,
            Self::Tool(_) => 10,
            Self::Driver(_) => 11,
            Self::Game(_) => 13,
            Self::Locked(_) => 14,
            Self::Requirement(_) | Self::Packages(_) => 12,
            Self::Fetch(_) => 20,
            Self::Source(_) => 30,
            Self::Build(_) => 40,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Config(_) => "config",
            Self::Tool(_) => "tool",
            Self::Driver(_) => "driver",
            Self::Game(_) => "game",
            Self::Locked(_) => "locked",
            Self::Requirement(_) | Self::Packages(_) => "requirement",
            Self::Fetch(_) => "fetch",
            Self::Source(_) => "source",
            Self::Build(_) => "build",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Config(message)
            | Self::Tool(message)
            | Self::Driver(message)
            | Self::Game(message)
            | Self::Locked(message)
            | Self::Requirement(message)
            | Self::Fetch(message)
            | Self::Source(message)
            | Self::Build(message) => message,
            Self::Packages(missing) => &missing.message,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

pub trait At<T> {
    fn at(self, what: impl fmt::Display) -> Result<T, Failure>;
}

impl<T> At<T> for std::io::Result<T> {
    fn at(self, what: impl fmt::Display) -> Result<T, Failure> {
        self.map_err(|error| Failure::Tool(format!("{what}: {error}")))
    }
}

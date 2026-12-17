use std::any::type_name;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::OnceLock;

use serde::Serialize;
use serde::de::DeserializeOwned;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(into = "String")]
pub enum Source {
    Default,
    File,
    Profile(String),
    Flag(String),
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("default"),
            Self::File => f.write_str("config.toml"),
            Self::Profile(name) => write!(f, "profile {name}"),
            Self::Flag(flag) => f.write_str(flag),
        }
    }
}

impl From<Source> for String {
    fn from(source: Source) -> Self {
        source.to_string()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Origins(BTreeMap<String, Source>);

impl Origins {
    pub fn of(&self, key: &str) -> &Source {
        self.0.get(key).unwrap_or(&Source::Default)
    }

    pub fn mark(&mut self, key: String, source: &Source) {
        self.0.insert(key, source.clone());
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub value: toml::Value,
    pub label: &'static str,
}

impl Choice {
    pub fn new<T: Serialize>(value: &T, label: &'static str) -> Self {
        Self {
            value: shown(value).unwrap_or_else(|| toml::Value::String(String::new())),
            label,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    Switch,
    Text,
    Path,
    Choice { options: Vec<Choice>, open: bool },
}

pub trait Setting {
    fn shape() -> Shape;
}

impl Setting for bool {
    fn shape() -> Shape {
        Shape::Switch
    }
}

impl Setting for crate::paths::Place {
    fn shape() -> Shape {
        Shape::Path
    }
}

impl<T: Setting> Setting for Option<T> {
    fn shape() -> Shape {
        T::shape()
    }
}

#[macro_export]
macro_rules! text {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl $crate::config::Setting for $ty {
                fn shape() -> $crate::config::Shape {
                    $crate::config::Shape::Text
                }
            }
        )+
    };
}

text!(String, Vec<String>, u32, u64, f32, f64, std::num::NonZeroU64);

#[macro_export]
macro_rules! choices {
    ($ty:ty { $($value:expr => $label:literal),+ $(,)? }) => {
        $crate::choices!(@ $ty, false, $($value => $label),+);
    };
    (open $ty:ty { $($value:expr => $label:literal),+ $(,)? }) => {
        $crate::choices!(@ $ty, true, $($value => $label),+);
    };
    (@ $ty:ty, $open:literal, $($value:expr => $label:literal),+) => {
        impl $crate::config::Setting for $ty {
            fn shape() -> $crate::config::Shape {
                let options: ::std::vec::Vec<(Self, &'static str)> = ::std::vec![$(($value, $label)),+];
                $crate::config::Shape::Choice {
                    options: options
                        .iter()
                        .map(|(value, label)| $crate::config::Choice::new(value, label))
                        .collect(),
                    open: $open,
                }
            }
        }
    };
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub key: String,
    pub value: Option<toml::Value>,
    pub source: Source,
    #[serde(skip)]
    pub title: String,
    #[serde(skip)]
    pub help: &'static str,
    #[serde(skip)]
    pub group: &'static str,
    #[serde(skip)]
    pub diagnostic: bool,
    #[serde(skip)]
    pub shape: Shape,
}

pub fn title(name: &str) -> String {
    let spaced = name.replace('_', " ");
    let mut letters = spaced.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

pub trait Section: Sized {
    type Layer: Default;
    const GROUP: &'static str;
    const DIAGNOSTIC: bool;

    fn apply(&mut self, layer: &Self::Layer, at: &str, source: &Source, origins: &mut Origins);

    fn set(layer: &mut Self::Layer, key: &str, raw: &str) -> Result<(), String>;

    fn entries(&self, at: &str, origins: &Origins, out: &mut Vec<Entry>);
}

pub fn key(at: &str, name: &str) -> String {
    if at.is_empty() {
        name.to_owned()
    } else {
        format!("{at}.{name}")
    }
}

pub fn shown<T: Serialize>(value: &T) -> Option<toml::Value> {
    toml::Value::try_from(value).ok()
}

pub fn name<T: Serialize>(value: &T) -> String {
    match shown(value) {
        Some(toml::Value::String(text)) => text,
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

pub fn value<T: DeserializeOwned>(raw: &str) -> Result<T, String> {
    let parsed = format!("value = {raw}")
        .parse::<toml::Table>()
        .ok()
        .and_then(|mut table| table.remove("value"));
    match parsed {
        None => text(raw),
        Some(value @ (toml::Value::Table(_) | toml::Value::Array(_) | toml::Value::String(_))) => {
            value.try_into::<T>().map_err(|error| error.message().to_owned())
        }
        Some(value) => value
            .try_into::<T>()
            .or_else(|error| text(raw).ok().ok_or_else(|| error.message().to_owned())),
    }
}

pub fn text<T: DeserializeOwned>(raw: &str) -> Result<T, String> {
    toml::Value::String(raw.to_owned())
        .try_into::<T>()
        .map_err(|error| error.message().to_owned())
}

pub fn unknown(key: &str) -> String {
    format!("{key} is not a key of the config")
}

pub struct Installed<T>(OnceLock<T>);

impl<T> Installed<T> {
    pub const fn new() -> Self {
        Self(OnceLock::new())
    }

    pub fn install(&self, value: T) {
        if self.0.set(value).is_err() {
            panic!("{} is installed once per process", type_name::<T>());
        }
    }

    pub fn get(&self) -> &T {
        self.0
            .get()
            .unwrap_or_else(|| panic!("{} is read before it was installed", type_name::<T>()))
    }

    /// The settings when installed; `None` before (unit tests run without them).
    pub fn try_get(&self) -> Option<&T> {
        self.0.get()
    }

    pub fn get_or_install(&self, value: impl FnOnce() -> T) -> &T {
        self.0.get_or_init(value)
    }
}

impl<T> Default for Installed<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[macro_export]
macro_rules! section {
    (
        $vis:vis struct $name:ident / $layer:ident $( as $group:literal )? $( for $audience:ident )? {
            $(
                $( #[title = $title:literal] )?
                $( #[help = $help:literal] )?
                $fvis:vis $field:ident : $ty:ty = $default:expr
            ),* $(,)?
        }
        $( maps { $( $mvis:vis $map:ident : BTreeMap<$k:ty, $v:ty> ),* $(,)? } )?
        $( sections { $( $svis:vis $sub:ident : $sty:ty ),* $(,)? } )?
        $( profiles $profile:ident )?
    ) => {
        #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
        $vis struct $name {
            $( $fvis $field: $ty, )*
            $($( $mvis $map: ::std::collections::BTreeMap<$k, $v>, )*)?
            $($( $svis $sub: $sty, )*)?
        }

        impl ::std::default::Default for $name {
            fn default() -> Self {
                Self {
                    $( $field: $default, )*
                    $($( $map: ::std::collections::BTreeMap::new(), )*)?
                    $($( $sub: <$sty as ::std::default::Default>::default(), )*)?
                }
            }
        }

        #[derive(Debug, Clone, Default, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        $vis struct $layer {
            $( #[serde(default)] pub $field: ::std::option::Option<$ty>, )*
            $($( #[serde(default)] pub $map: ::std::collections::BTreeMap<$k, $v>, )*)?
            $($( #[serde(default)] pub $sub: <$sty as $crate::config::Section>::Layer, )*)?
            $( #[serde(default)] pub $profile: ::std::collections::BTreeMap<::std::string::String, $layer>, )?
        }

        impl $crate::config::Section for $name {
            type Layer = $layer;
            const GROUP: &'static str = $crate::section!(@group $name $(, $group)?);
            const DIAGNOSTIC: bool = $crate::section!(@audience $($audience)?);

            fn apply(
                &mut self,
                layer: &$layer,
                at: &str,
                source: &$crate::config::Source,
                origins: &mut $crate::config::Origins,
            ) {
                $(
                    if let ::std::option::Option::Some(value) = &layer.$field {
                        self.$field = ::std::clone::Clone::clone(value);
                        origins.mark($crate::config::key(at, stringify!($field)), source);
                    }
                )*
                $($(
                    for (name, value) in &layer.$map {
                        self.$map.insert(::std::clone::Clone::clone(name), ::std::clone::Clone::clone(value));
                        let map = $crate::config::key(at, stringify!($map));
                        origins.mark($crate::config::key(&map, &$crate::config::name(name)), source);
                    }
                )*)?
                $($(
                    $crate::config::Section::apply(
                        &mut self.$sub,
                        &layer.$sub,
                        &$crate::config::key(at, stringify!($sub)),
                        source,
                        origins,
                    );
                )*)?
            }

            fn set(layer: &mut $layer, key: &str, raw: &str) -> ::std::result::Result<(), ::std::string::String> {
                $(
                    if key == stringify!($field) {
                        layer.$field = ::std::option::Option::Some($crate::config::value(raw)?);
                        return ::std::result::Result::Ok(());
                    }
                )*
                $($(
                    if let ::std::option::Option::Some(name) = key.strip_prefix(concat!(stringify!($map), ".")) {
                        let name: $k = $crate::config::text(name)?;
                        let value: $v = $crate::config::value(raw)?;
                        layer.$map.insert(name, value);
                        return ::std::result::Result::Ok(());
                    }
                )*)?
                $($(
                    if let ::std::option::Option::Some(rest) = key.strip_prefix(concat!(stringify!($sub), ".")) {
                        return <$sty as $crate::config::Section>::set(&mut layer.$sub, rest, raw)
                            .map_err(|error| if error == $crate::config::unknown(rest) {
                                $crate::config::unknown(key)
                            } else {
                                error
                            });
                    }
                )*)?
                ::std::result::Result::Err($crate::config::unknown(key))
            }

            fn entries(
                &self,
                at: &str,
                origins: &$crate::config::Origins,
                out: &mut ::std::vec::Vec<$crate::config::Entry>,
            ) {
                $(
                    let key = $crate::config::key(at, stringify!($field));
                    out.push($crate::config::Entry {
                        value: $crate::config::shown(&self.$field),
                        source: ::std::clone::Clone::clone(origins.of(&key)),
                        key,
                        title: $crate::section!(@title $field $(, $title)?),
                        help: $crate::section!(@help $($help)?),
                        group: Self::GROUP,
                        diagnostic: Self::DIAGNOSTIC,
                        shape: <$ty as $crate::config::Setting>::shape(),
                    });
                )*
                $($(
                    let map = $crate::config::key(at, stringify!($map));
                    if self.$map.is_empty() {
                        out.push($crate::config::Entry {
                            value: $crate::config::shown(&self.$map),
                            source: $crate::config::Source::Default,
                            key: map.clone(),
                            title: $crate::config::title(stringify!($map)),
                            help: "",
                            group: Self::GROUP,
                            diagnostic: Self::DIAGNOSTIC,
                            shape: $crate::config::Shape::Text,
                        });
                    }
                    for (name, value) in &self.$map {
                        let name = $crate::config::name(name);
                        let key = $crate::config::key(&map, &name);
                        out.push($crate::config::Entry {
                            value: $crate::config::shown(value),
                            source: ::std::clone::Clone::clone(origins.of(&key)),
                            key,
                            title: name,
                            help: "",
                            group: Self::GROUP,
                            diagnostic: Self::DIAGNOSTIC,
                            shape: <$v as $crate::config::Setting>::shape(),
                        });
                    }
                )*)?
                $($(
                    let from = out.len();
                    $crate::config::Section::entries(
                        &self.$sub,
                        &$crate::config::key(at, stringify!($sub)),
                        origins,
                        out,
                    );
                    if !at.is_empty() {
                        for entry in &mut out[from..] {
                            entry.group = Self::GROUP;
                            entry.diagnostic = Self::DIAGNOSTIC;
                        }
                    }
                )*)?
            }
        }
    };
    (@group $name:ident) => { stringify!($name) };
    (@group $name:ident, $group:literal) => { $group };
    (@audience) => { false };
    (@audience diagnostics) => { true };
    (@title $field:ident) => { $crate::config::title(stringify!($field)) };
    (@title $field:ident, $title:literal) => { ::std::string::String::from($title) };
    (@help) => { "" };
    (@help $help:literal) => { $help };
}

#[macro_export]
macro_rules! bounded {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident($ty:ty) $(= $default:expr)?, $value:ident if $check:expr, $expected:literal
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, PartialOrd, serde::Serialize)]
        #[serde(transparent)]
        $vis struct $name($ty);

        impl $name {
            pub const fn get(self) -> $ty {
                self.0
            }

            pub fn new($value: $ty) -> ::std::result::Result<Self, ::std::string::String> {
                if $check {
                    ::std::result::Result::Ok(Self($value))
                } else {
                    ::std::result::Result::Err(format!("{:?} is not {}", $value, $expected))
                }
            }
        }

        $(
            impl ::std::default::Default for $name {
                fn default() -> Self {
                    Self($default)
                }
            }
        )?

        $crate::text!($name);

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> ::std::result::Result<Self, D::Error> {
                let value = <$ty as serde::Deserialize>::deserialize(deserializer)?;
                Self::new(value).map_err(<D::Error as serde::de::Error>::custom)
            }
        }
    };
}

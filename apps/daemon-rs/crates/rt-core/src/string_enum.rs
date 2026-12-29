/// A TS string union: the enum, its wire spellings, `ALL` in declared order, `as_str`, `from_name`, `Display` and
/// serde that refuses any other spelling. With a final `..Other`, unknown spellings are kept as `Other(String)`. With a final
/// `..Unknown` serde keeps them too, as `Unknown(&'static str)`: the enum stays `Copy`, and `from_name` still answers `None` for
/// them. That is for values TS only casts when it reads a record back, and names as a closed list everywhere else.
///
/// `rt::string_enum! { /** doc */ pub enum Mode { Plan = "plan", FullAccess = "full-access" } }`
#[macro_export]
macro_rules! string_enum {
    ($(#[$m:meta])* $vis:vis enum $name:ident { $($(#[$vm:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        $vis enum $name { $($(#[$vm])* $variant),+ }
        impl $name {
            /// Every value, in declared order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            /// The wire spelling.
            pub const fn as_str(self) -> &'static str { match self { $($name::$variant => $text),+ } }
            /// The value spelled exactly `name`.
            pub fn from_name(name: &str) -> Option<Self> { match name { $($text => Some($name::$variant),)+ _ => None } }
        }
        $crate::string_enum!(@common $name);
        impl<'de> $crate::string_enum::serde::Deserialize<'de> for $name {
            fn deserialize<D: $crate::string_enum::serde::Deserializer<'de>>(d: D) -> ::std::result::Result<Self, D::Error> {
                let s = <::std::string::String as $crate::string_enum::serde::Deserialize>::deserialize(d)?;
                Self::from_name(&s).ok_or_else(|| $crate::string_enum::serde::de::Error::unknown_variant(&s, &[$($text),+]))
            }
        }
    };
    ($(#[$m:meta])* $vis:vis enum $name:ident { $($(#[$vm:meta])* $variant:ident = $text:literal),+ , ..Other }) => {
        $(#[$m])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        $vis enum $name { $($(#[$vm])* $variant,)+ /** Any other spelling, as read. */ Other(::std::string::String) }
        impl $name {
            /// Every known value, in declared order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            /// The wire spelling.
            pub fn as_str(&self) -> &str { match self { $($name::$variant => $text,)+ $name::Other(s) => s } }
            /// The known value spelled `name`, else `Other`.
            pub fn from_name(name: &str) -> Self { match name { $($text => $name::$variant,)+ other => $name::Other(other.to_owned()) } }
        }
        $crate::string_enum!(@common $name);
        impl<'de> $crate::string_enum::serde::Deserialize<'de> for $name {
            fn deserialize<D: $crate::string_enum::serde::Deserializer<'de>>(d: D) -> ::std::result::Result<Self, D::Error> {
                Ok(Self::from_name(&<::std::string::String as $crate::string_enum::serde::Deserialize>::deserialize(d)?))
            }
        }
    };
    ($(#[$m:meta])* $vis:vis enum $name:ident { $($(#[$vm:meta])* $variant:ident = $text:literal),+ , ..Unknown }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        $vis enum $name { $($(#[$vm])* $variant,)+ /** Any other spelling, as read from a record another version wrote. */ Unknown(&'static str) }
        impl $name {
            /// Every known value, in declared order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            /// The wire spelling.
            pub const fn as_str(self) -> &'static str { match self { $($name::$variant => $text,)+ $name::Unknown(s) => s } }
            /// The known value spelled exactly `name`.
            pub fn from_name(name: &str) -> Option<Self> { match name { $($text => Some($name::$variant),)+ _ => None } }
        }
        impl ::std::convert::From<&str> for $name {
            /// The value spelled `name`, known or not.
            fn from(name: &str) -> Self { Self::from_name(name).unwrap_or_else(|| $name::Unknown($crate::string_enum::kept(name))) }
        }
        $crate::string_enum!(@common $name);
        impl<'de> $crate::string_enum::serde::Deserialize<'de> for $name {
            fn deserialize<D: $crate::string_enum::serde::Deserializer<'de>>(d: D) -> ::std::result::Result<Self, D::Error> {
                Ok(<::std::string::String as $crate::string_enum::serde::Deserialize>::deserialize(d)?.as_str().into())
            }
        }
    };
    (@common $name:ident) => {
        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result { f.write_str(self.as_str()) }
        }
        impl $crate::string_enum::serde::Serialize for $name {
            fn serialize<S: $crate::string_enum::serde::Serializer>(&self, s: S) -> ::std::result::Result<S::Ok, S::Error> { s.serialize_str(self.as_str()) }
        }
    };
}

/// TS `interface A extends B`: `A` derefs to the field holding its flattened `B`.
///
/// `rt::extends!(Detail.summary: Summary, Child.session: SessionRef);`
#[macro_export]
macro_rules! extends {
    ($($name:ident.$field:ident: $base:ident),+ $(,)?) => {
        $(
            impl ::std::ops::Deref for $name {
                type Target = $base;
                fn deref(&self) -> &$base { &self.$field }
            }
            impl ::std::ops::DerefMut for $name {
                fn deref_mut(&mut self) -> &mut $base { &mut self.$field }
            }
        )+
    };
}

#[doc(hidden)]
pub use serde;

/// The spelling of an `Unknown` value, for the life of the process: each distinct one is stored once.
#[doc(hidden)]
pub fn kept(name: &str) -> &'static str {
    static NAMES: std::sync::Mutex<std::collections::BTreeSet<&'static str>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut names = NAMES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(name) = names.get(name) {
        return name;
    }
    let name: &'static str = Box::leak(name.into());
    names.insert(name);
    name
}

#[cfg(test)]
mod tests {
    crate::string_enum! { /** Closed. */ pub enum Mode { Plan = "plan", FullAccess = "full-access" } }
    crate::string_enum! { pub enum Status { Ended = "ended", ..Unknown } }
    crate::string_enum! { pub enum Agent { Claude = "claude", Codex = "codex", ..Other } }

    #[test]
    fn closed_refuses_and_open_keeps_unknown_spellings() {
        assert_eq!(serde_json::from_str::<Mode>("\"full-access\"").unwrap(), Mode::FullAccess);
        assert!(serde_json::from_str::<Mode>("\"x\"").is_err());
        let a: Agent = serde_json::from_str("\"new\"").unwrap();
        assert_eq!((a.clone(), serde_json::to_string(&a).unwrap()), (Agent::Other("new".into()), "\"new\"".into()));
    }

    #[test]
    fn an_unknown_spelling_of_a_copy_enum_is_kept_and_never_a_known_name() {
        let read = |text: &str| serde_json::from_str::<Status>(text).unwrap();
        assert_eq!(read("\"ended\""), Status::Ended);
        let paused = read("\"paused\"");
        assert_eq!((paused, paused.as_str(), serde_json::to_string(&paused).unwrap()), (Status::Unknown("paused"), "paused", "\"paused\"".into()));
        assert!(std::ptr::eq(paused.as_str(), read("\"paused\"").as_str()));
        assert_eq!((Status::from_name("paused"), Status::ALL.len()), (None, 1));
        assert!(serde_json::from_str::<Status>("5").is_err());
    }
}

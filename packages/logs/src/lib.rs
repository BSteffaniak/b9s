#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Log lines for `b9s`, without I/O: each line read once into a
//! [`Record`] (level, format, time, message, fields), per-app formats from
//! `[[logs.formats]]` ([`Rules`]), and the logs query language ([`Query`]).
//!
//! Levels are exact: they come only from formats that state them (JSON
//! level keys, logfmt `level=`, klog's letter, a configured pattern), never
//! from guessing at words in plain text.

pub mod level;
pub mod query;
pub mod record;
pub mod rules;

pub use level::{Level, LevelSet};
pub use query::{Facts, Query};
pub use record::{Detector, Field, Format, Mode, Record};
pub use rules::{RuleProblem, Rules, SourceFacts};

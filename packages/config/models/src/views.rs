//! Custom table columns per kind (`[views."<kind>"]`), in the spirit of
//! k9s's `views.yaml`.
//!
//! ```toml
//! [views.pods]
//! columns = ["NAME", "READY", "IMAGE:.spec.containers[*].image", "TEAM:.metadata.labels.team|R", "AGE"]
//! ```
//!
//! Each entry is a column, in order: a column the table already has (the
//! server's or b9s's, by header, any case) kept where it is listed, or
//! `HEADER:jsonpath` for a new one read from each row's object. A suffix
//! after `|` adds flags: `R` right-aligns, `N` sorts as numbers, `W` shows
//! the column only in wide mode, `H` hides it. Columns not listed are not
//! shown (the namespace column still is, across every namespace).

use serde::{Deserialize, Serialize};

/// One kind's view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ViewSettings {
    /// The columns, in order (see the module docs).
    pub columns: Vec<String>,
    /// Where it was set (filled by the loader, for located warnings).
    #[serde(skip)]
    pub origin: Option<String>,
}

/// A column as configured.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // k9s's four independent flags
pub struct ColumnSpec {
    /// The header (`IMAGE`).
    pub header: String,
    /// The `JSONPath` its values come from (`None`: a column the table
    /// has).
    pub path: Option<String>,
    /// `|R`: right-aligned.
    pub right: bool,
    /// `|N`: sorted as numbers.
    pub numeric: bool,
    /// `|W`: only in wide mode.
    pub wide: bool,
    /// `|H`: not shown.
    pub hidden: bool,
}

impl ColumnSpec {
    /// Parse `HEADER`, `HEADER:jsonpath` and either with `|flags`.
    ///
    /// # Errors
    ///
    /// * What is wrong: no header, an empty path, an unknown flag
    pub fn parse(spec: &str) -> Result<Self, String> {
        let spec = spec.trim();
        let (body, flags) = match spec.rsplit_once('|') {
            Some((body, flags))
                if !flags.trim().is_empty()
                    && flags.trim().chars().all(|c| c.is_ascii_alphabetic()) =>
            {
                (body, flags.trim())
            }
            _ => (spec, ""),
        };
        let mut out = Self::default();
        for flag in flags.chars() {
            match flag.to_ascii_uppercase() {
                'R' => out.right = true,
                'N' => out.numeric = true,
                'W' => out.wide = true,
                'H' => out.hidden = true,
                other => {
                    return Err(format!(
                        "`{spec}`: unknown flag `{other}` (R right-aligns, N sorts as numbers, W wide only, H hidden)"
                    ));
                }
            }
        }
        let (header, path) = match body.split_once(':') {
            Some((header, path)) => {
                let path = path.trim();
                if path.is_empty() {
                    return Err(format!("`{spec}`: no JSONPath after `:`"));
                }
                (header, Some(path.to_owned()))
            }
            None => (body, None),
        };
        let header = header.trim();
        if header.is_empty() {
            return Err(format!("`{spec}`: no header"));
        }
        header.clone_into(&mut out.header);
        out.path = path;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_paths_and_flags() {
        let named = ColumnSpec::parse("READY").unwrap();
        assert_eq!(named.header, "READY");
        assert_eq!(named.path, None);
        let path = ColumnSpec::parse("IMAGE:.spec.containers[*].image").unwrap();
        assert_eq!(path.header, "IMAGE");
        assert_eq!(path.path.as_deref(), Some(".spec.containers[*].image"));
        let flagged = ColumnSpec::parse("TEAM:.metadata.labels.team|R").unwrap();
        assert!(flagged.right && !flagged.numeric);
        assert_eq!(flagged.path.as_deref(), Some(".metadata.labels.team"));
        let all = ColumnSpec::parse("RESTARTS|nwh").unwrap();
        assert!(all.numeric && all.wide && all.hidden && !all.right);
        // A path with a colon inside quotes keeps it.
        let quoted = ColumnSpec::parse("X:.metadata.annotations['a:b']").unwrap();
        assert_eq!(quoted.path.as_deref(), Some(".metadata.annotations['a:b']"));
    }

    #[test]
    fn problems_name_the_entry() {
        assert!(ColumnSpec::parse("").unwrap_err().contains("no header"));
        assert!(ColumnSpec::parse(":.a").unwrap_err().contains("no header"));
        assert!(ColumnSpec::parse("A:").unwrap_err().contains("no JSONPath"));
        assert!(
            ColumnSpec::parse("A|Q")
                .unwrap_err()
                .contains("unknown flag `Q`")
        );
    }
}

//! The process environment, and secrets read from files.
//!
//! Every variable a binary reads comes through here: [`process`] is the one
//! raw read (`clippy.toml` disallows `std::env::var` elsewhere), and
//! [`secret`] is how a credential is read. A secret `X` may instead be given
//! as `X_FILE`, a path whose contents are the value, the form Compose's
//! `secrets:` mounts at `/run/secrets/<name>`. The environment then holds a
//! path, and `docker inspect` or a crash report shows no credential.
//!
//! - A blank `X` or `X_FILE` counts as unset, as every reader treats a blank
//!   value, so a `.env` can keep `X=` beside `X_FILE=…`.
//! - `X` and `X_FILE` both set is an error naming the two.
//! - A file that cannot be read, or holds nothing but whitespace, is an
//!   error naming the variable and the path. No error carries the contents.
//! - One trailing line break is dropped: `echo token > file` writes one.
//!
//! [`secret`] reads the variables through a lookup, so a loader tested over
//! a map reads `X_FILE` from that map too.

use std::{
    io,
    path::{Path, PathBuf},
};

/// What is appended to a secret's name for the variable that names its file.
pub const FILE_SUFFIX: &str = "_FILE";

/// The variable naming `name`'s file: `name` + [`FILE_SUFFIX`].
#[must_use]
pub fn file_var(name: &str) -> String {
    format!("{name}{FILE_SUFFIX}")
}

/// A variable of the process environment, or `None` when it is unset or not
/// UTF-8. Pass it as the lookup a loader takes; read a secret with
/// [`secret`] over it.
#[must_use]
pub fn process(name: &str) -> Option<String> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the one raw read of the environment"
    )]
    std::env::var(name).ok()
}

/// [`process`] for a value that need not be UTF-8 (a path, a variable
/// passed on to a child process).
#[must_use]
pub fn process_os(name: &str) -> Option<std::ffi::OsString> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the one raw read of the environment"
    )]
    std::env::var_os(name)
}

/// Why a secret cannot be read. Names variables and a path, never a value.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// Both forms are set, so which one wins would be a guess.
    #[error("{var} and {var}_FILE are both set: keep one")]
    Both {
        /// The secret's variable.
        var: String,
    },
    /// The file cannot be read.
    #[error("{var}_FILE names {}, which cannot be read: {cause}", path.display())]
    Unreadable {
        /// The secret's variable.
        var: String,
        /// The path `X_FILE` holds.
        path: PathBuf,
        /// What reading it said (the OS's reason; never the contents).
        cause: io::Error,
    },
    /// `X_FILE` holds no `/`, so it is likely the value itself pasted into
    /// the wrong variable, and it is not quoted back.
    #[error(
        "{var}_FILE must be a path with a `/` in it (/run/secrets/<name>, or ./<name>); its value is not shown, in case it is the secret itself"
    )]
    NotAPath {
        /// The secret's variable.
        var: String,
    },
    /// The file holds nothing but whitespace.
    #[error("{var}_FILE names {}, which is empty", path.display())]
    Empty {
        /// The secret's variable.
        var: String,
        /// The path `X_FILE` holds.
        path: PathBuf,
    },
}

impl SecretError {
    /// The secret's variable (`X`, not `X_FILE`).
    #[must_use]
    pub fn var(&self) -> &str {
        match self {
            Self::Both { var }
            | Self::NotAPath { var }
            | Self::Unreadable { var, .. }
            | Self::Empty { var, .. } => var,
        }
    }
}

/// The secret `name`: `name` when it is set, else the contents of the file
/// `name_FILE` names, else `None`. Variables come from `vars`; the file is
/// read from disk.
///
/// # Errors
/// [`SecretError`].
pub fn secret(
    name: &str,
    vars: impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, SecretError> {
    secret_with(name, vars, |p| std::fs::read_to_string(p))
}

/// [`secret`] with the file read by `read` (tests; a caller that cannot see
/// the files the process will).
///
/// # Errors
/// [`SecretError`].
pub fn secret_with(
    name: &str,
    vars: impl Fn(&str) -> Option<String>,
    read: impl FnOnce(&Path) -> io::Result<String>,
) -> Result<Option<String>, SecretError> {
    let set = |k: &str| vars(k).filter(|v| !v.trim().is_empty());
    let value = set(name);
    let Some(path) = set(&file_var(name)) else {
        return Ok(value);
    };
    if value.is_some() {
        return Err(SecretError::Both {
            var: name.to_owned(),
        });
    }
    let path = path.trim();
    if !path.contains('/') {
        return Err(SecretError::NotAPath {
            var: name.to_owned(),
        });
    }
    let path = PathBuf::from(path);
    let text = read(&path).map_err(|cause| SecretError::Unreadable {
        var: name.to_owned(),
        path: path.clone(),
        cause,
    })?;
    let text = text
        .strip_suffix('\n')
        .map_or(text.as_str(), |t| t.strip_suffix('\r').unwrap_or(t));
    if text.trim().is_empty() {
        return Err(SecretError::Empty {
            var: name.to_owned(),
            path,
        });
    }
    Ok(Some(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k| map.get(k).cloned()
    }

    fn file(contents: &'static str) -> impl FnOnce(&Path) -> io::Result<String> {
        move |p| {
            assert_eq!(p, Path::new("/run/secrets/t"));
            Ok(contents.to_owned())
        }
    }

    fn unread(_: &Path) -> io::Result<String> {
        Err(io::Error::other("must not be read"))
    }

    #[test]
    fn the_variable_is_read_as_given() -> Result<(), SecretError> {
        assert_eq!(
            secret_with("T", vars(&[("T", " tok ")]), unread)?.as_deref(),
            Some(" tok ")
        );
        assert_eq!(secret_with("T", vars(&[]), unread)?, None);
        assert_eq!(secret_with("T", vars(&[("T", "  ")]), unread)?, None);
        Ok(())
    }

    #[test]
    fn the_file_is_read_with_one_line_break_dropped() -> Result<(), SecretError> {
        for (contents, want) in [
            ("tok", "tok"),
            ("tok\n", "tok"),
            ("tok\r\n", "tok"),
            ("tok\n\n", "tok\n"),
        ] {
            let got = secret_with(
                "T",
                vars(&[("T_FILE", " /run/secrets/t "), ("T", "")]),
                file(contents),
            )?;
            assert_eq!(got.as_deref(), Some(want), "{contents:?}");
        }
        Ok(())
    }

    #[test]
    fn both_set_is_refused_naming_both() {
        let err = secret_with("T", vars(&[("T", "a"), ("T_FILE", "/x")]), unread);
        assert!(matches!(&err, Err(e @ SecretError::Both { .. })
                if e.to_string() == "T and T_FILE are both set: keep one"));
    }

    #[test]
    fn an_unreadable_or_empty_file_names_the_path_and_not_the_contents() {
        let gone = secret_with("T", vars(&[("T_FILE", "/run/secrets/t")]), |_| {
            Err(io::Error::from(io::ErrorKind::NotFound))
        });
        assert!(gone.is_err_and(|e| {
            let text = e.to_string();
            e.var() == "T" && text.starts_with("T_FILE names /run/secrets/t, which cannot be read")
        }));
        for blank in ["", "\n", " \t\r\n"] {
            let empty = secret_with("T", vars(&[("T_FILE", "/run/secrets/t")]), file(blank));
            assert!(
                empty
                    .is_err_and(|e| e.to_string() == "T_FILE names /run/secrets/t, which is empty")
            );
        }
    }

    #[test]
    fn a_value_in_place_of_a_path_is_not_quoted() {
        let err = secret_with("T", vars(&[("T_FILE", "sk-ant-pasted-key")]), unread);
        assert!(err.is_err_and(|e| matches!(e, SecretError::NotAPath { .. })
            && e.var() == "T"
            && !e.to_string().contains("sk-ant")));
    }

    #[test]
    fn a_real_file_is_read() -> Result<(), Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!("judge-env-{}", std::process::id()));
        std::fs::write(&path, "from-disk\n")?;
        let got = secret("T", vars(&[("T_FILE", &path.to_string_lossy())]));
        std::fs::remove_file(&path)?;
        assert_eq!(got?.as_deref(), Some("from-disk"));
        Ok(())
    }
}

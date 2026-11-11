// SPDX-License-Identifier: Apache-2.0
//! Named sets of variables to seed VMs with, one file per name under
//! `$XDG_CONFIG_HOME/snark/environments` (default `~/.config/snark`):
//!
//! ```yaml
//! # ~/.config/snark/environments/gh.yaml  ->  snark create --env-add gh
//! environment:
//!   - GITHUB_TOKEN: $GITHUB_TOKEN
//!   - GIT_EMAIL: $GIT_EMAIL
//! ```
//!
//! A value is a template: `$NAME` (or `${NAME}`) resolves from this machine's environment when the
//! file loads, `$$` stands for a literal `$`. The guest sees literals because `/etc/environment` —
//! the only file the guest's `pam_env` reads — is parsed as `KEY=VAL` lines with no expansion at
//! all, so nothing host-side can survive the trip to the VM.

use crate::config::config_dir;
use crate::{Error, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// One `environments/<name>.yaml`.
#[derive(Debug, Clone)]
pub struct EnvFile {
    pub name: String,
    /// `(name, value)` pairs in file order, `$NAME` already resolved.
    pub vars: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct Doc {
    #[serde(default)]
    environment: Vec<HashMap<String, String>>,
}

impl EnvFile {
    /// Where the named files live.
    pub fn dir() -> PathBuf {
        config_dir().join("environments")
    }

    pub fn path(name: &str) -> PathBuf {
        Self::dir().join(format!("{name}.yaml"))
    }

    /// Names the files define, sorted: for `--env-add` completion, and for the error of a name
    /// nothing defines.
    pub fn names() -> Vec<String> {
        let mut v: Vec<String> = match fs::read_dir(Self::dir()) {
            Ok(rd) => rd
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    if p.extension()? != "yaml" {
                        return None;
                    }
                    p.file_stem().and_then(|s| s.to_str()).map(str::to_string)
                })
                .collect(),
            Err(_) => return vec![],
        };
        v.sort();
        v
    }

    /// Entries as written, one variable per entry, before any value is resolved.
    fn parse(path: &Path, name: &str) -> Result<Vec<(String, String)>> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return match Self::names()[..] {
                    [] => Err(Error::msg(format!(
                        "no environments defined: write {} to {}",
                        name,
                        Self::dir().display()
                    ))),
                    ref avail => Err(Error::msg(format!(
                        "no environment {name:?} (available: {})",
                        avail.join(", ")
                    ))),
                };
            }
            Err(e) => return Err(e.into()),
        };
        let doc: Doc =
            noyalib::from_str(&text).map_err(|e| Error::msg(format!("{}: {e}", path.display())))?;
        doc.environment
            .into_iter()
            .map(|entry| {
                let mut it = entry.into_iter();
                let (k, v) = it.next().ok_or_else(|| {
                    Error::msg(format!(
                        "{name}: an entry needs a variable and a value, as in `- GITHUB_TOKEN: $GITHUB_TOKEN`"
                    ))
                })?;
                if it.next().is_some() {
                    return Err(Error::msg(format!(
                        "{name}: {k} shares its entry with another variable; use one entry per variable"
                    )));
                }
                Ok((k, v))
            })
            .collect()
    }

    /// Load `<name>.yaml` with every value resolved against this machine's environment.
    pub fn load(name: &str) -> Result<Self> {
        let mut vars = vec![];
        for (k, raw) in Self::parse(&Self::path(name), name)? {
            let v = expand(&k, &raw, name)?;
            check_var(&k, &v, name)?;
            put(&mut vars, k, v);
        }
        Ok(EnvFile {
            name: name.to_string(),
            vars,
        })
    }

    /// [`EnvFile::load`] for each name, in order.
    pub fn load_all(names: &[String]) -> Result<Vec<EnvFile>> {
        names.iter().map(|n| Self::load(n)).collect()
    }

    /// Variable names `<name>.yaml` lists, without touching its values: removal matches names and
    /// ignores whatever the VM currently holds, so an unset `$NAME` here must not stop it.
    pub fn keys_of(name: &str) -> Result<Vec<String>> {
        Ok(Self::parse(&Self::path(name), name)?
            .into_iter()
            .map(|(k, _)| k)
            .collect())
    }
}

/// Set, or replace in place so a later file wins on a repeated name while order holds.
fn put(vars: &mut Vec<(String, String)>, k: String, v: String) {
    match vars.iter_mut().find(|(old, _)| *old == k) {
        Some(slot) => slot.1 = v,
        None => vars.push((k, v)),
    }
}

/// Names merged over several files, later files winning on a repeated name, as `NAME=value`.
pub fn merge(files: &[EnvFile]) -> Vec<String> {
    let mut merged = vec![];
    for f in files {
        for (k, v) in &f.vars {
            put(&mut merged, k.clone(), v.clone());
        }
    }
    merged
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect()
}

/// `$NAME` and `${NAME}` from this machine's environment; `$$` for a literal `$`.
fn expand(k: &str, raw: &str, file: &str) -> Result<String> {
    let err = |m: String| Error::msg(format!("{file}: {m}"));
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some((lit, tail)) = rest.split_once('$') {
        out.push_str(lit);
        rest = tail;
        if let Some(t) = rest.strip_prefix('$') {
            out.push('$');
            rest = t;
            continue;
        }
        let (name, tail) = match rest.strip_prefix('{') {
            Some(t) => match t.find('}') {
                Some(end) => (&t[..end], &t[end + 1..]),
                None => return Err(err(format!("{k}: value ends inside a ${{"))),
            },
            None => {
                let n = rest
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count();
                (&rest[..n], &rest[n..])
            }
        };
        if name.is_empty() {
            out.push('$');
            continue;
        }
        let v = std::env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| err(format!("{k}: {name} is unset or empty in this environment")))?;
        out.push_str(&v);
        rest = tail;
    }
    out.push_str(rest);
    Ok(out)
}

fn quoted(c: char) -> bool {
    matches!(c, '\'' | '"')
}

/// The guest reads `/etc/environment` through `pam_env`, which cuts a value at the first `#`,
/// strips matching quotes around it, and allows only letters, digits and `_` in a name.
fn check_var(k: &str, v: &str, file: &str) -> Result<()> {
    let err = |m: String| Error::msg(format!("{file}: {m}"));
    if k.is_empty()
        || k.starts_with(|c: char| c.is_ascii_digit())
        || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(err(format!(
            "{k}: a variable name is letters, digits and _"
        )));
    }
    if v.contains('#') {
        return Err(err(format!(
            "{k}: its value holds #, which the VM cuts there"
        )));
    }
    if v.chars().any(|c| c.is_control()) || v.trim() != v {
        return Err(err(format!(
            "{k}: its value holds whitespace the VM cannot hold"
        )));
    }
    if v.chars().count() > 1 && v.starts_with(quoted) && v.ends_with(quoted) {
        return Err(err(format!(
            "{k}: its value is quoted, which the VM strips"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::envfile::{merge, EnvFile};
    use std::fs;
    use std::sync::MutexGuard;

    fn write(name: &str, body: &str) {
        let dir = EnvFile::dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{name}.yaml")), body).unwrap();
    }

    /// `XDG_CONFIG_HOME` is process-wide, so whoever holds this lock owns it.
    fn env_lock() -> MutexGuard<'static, ()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn config_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("snark-envfile-{tag}"));
        let _ = fs::remove_dir_all(&d);
        std::env::set_var("XDG_CONFIG_HOME", &d);
        d
    }

    /// Gives up `XDG_CONFIG_HOME` once the files under it are gone.
    fn release(dir: std::path::PathBuf, lock: MutexGuard<'static, ()>) {
        drop(lock);
        std::env::remove_var("XDG_CONFIG_HOME");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_resolves_names_and_merges_later_files() {
        let lock = env_lock();
        let dir = config_dir("load");
        std::env::set_var("SNARK_TEST_SECRET", "ghp_abc123");
        write(
            "gh",
            "environment:\n  - GITHUB_TOKEN: $SNARK_TEST_SECRET\n  - GIT_EMAIL: a@b.c\n",
        );
        write("more", "environment:\n  - GITHUB_TOKEN: '$$literal'\n");
        let one = EnvFile::load("gh").unwrap();
        assert_eq!(
            one.vars,
            vec![
                ("GITHUB_TOKEN".into(), "ghp_abc123".into()),
                ("GIT_EMAIL".into(), "a@b.c".into()),
            ]
        );
        assert_eq!(EnvFile::keys_of("more").unwrap().join(" "), "GITHUB_TOKEN");
        let all = EnvFile::load_all(&["gh".into(), "more".into()]).unwrap();
        // the later file wins, at the position the first mention holds
        assert_eq!(
            merge(&all).join(" "),
            "GITHUB_TOKEN=$literal GIT_EMAIL=a@b.c"
        );
        assert!(EnvFile::load("nope")
            .unwrap_err()
            .message
            .contains("available: gh, more"));
        release(dir, lock);
    }

    #[test]
    fn rejects_values_the_guest_cannot_hold() {
        let lock = env_lock();
        let dir = config_dir("reject");
        std::env::set_var("SNARK_TEST_MISSING", "");
        for (body, want) in [
            (
                "environment:\n  - A: $SNARK_TEST_MISSING\n",
                "is unset or empty",
            ),
            ("environment:\n  - A: 'a#b'\n", "cuts there"),
            ("environment:\n  - A: \"a\\tb\"\n", "cannot hold"),
            ("environment:\n  - '1A': b\n", "letters, digits"),
            ("environment:\n  - A: b\n  - A: c\n", ""),
        ] {
            write("bad", body);
            let got = EnvFile::load("bad").map(|f| f.vars);
            match (body, got) {
                ("environment:\n  - A: b\n  - A: c\n", Ok(vars)) => {
                    assert_eq!(vars, vec![("A".into(), "c".into())]);
                }
                (_, Err(e)) => assert!(e.message.contains(want), "{want}: {}", e.message),
                (_, Ok(vars)) => panic!("accepted {body}: {vars:?}"),
            }
        }
        release(dir, lock);
    }
}

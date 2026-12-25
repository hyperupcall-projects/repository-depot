//! The clone root's folder layout, with GitHub owners and numbered suffixes for clashes.

use std::collections::HashSet;
use std::path::Path;

/// The letter folder for a repo name: its first character lowercased, or `_` when that
/// isn't an ASCII letter or digit (`.github` → `_`).
pub fn letter_for(name: &str) -> char {
    match name.chars().next() {
        Some(c) if c.is_ascii_alphanumeric() => c.to_ascii_lowercase(),
        _ => '_',
    }
}

/// Splits a folder name into the repo name and its clash number: `react~2` → (`react`, Some(2)).
/// GitHub doesn't allow `~` in repo names, so a `~N` ending is always ours.
pub fn split_suffix(folder: &str) -> (&str, Option<u32>) {
    if let Some((base, number)) = folder.rsplit_once('~')
        && !base.is_empty()
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && let Ok(number) = number.parse::<u32>()
        && number >= 2
    {
        return (base, Some(number));
    }
    (folder, None)
}

/// Where a repo belongs, ignoring clashes: `react` → `r/react`.
pub fn expected_path(name: &str) -> String {
    format!("{}/{}", letter_for(name), name)
}

/// Whether a folder uses the repo name or its owner-qualified form, with an optional `~N`.
pub fn matches_name(folder: &str, name: &str, owner: Option<&str>) -> bool {
    let (base, _) = split_suffix(folder);
    base.eq_ignore_ascii_case(name)
        || owner.is_some_and(|owner| {
            base.split_once('+').is_some_and(|(repo, suffix)| {
                repo.eq_ignore_ascii_case(name) && suffix.eq_ignore_ascii_case(owner)
            })
        })
}

/// Whether a relative path uses the right letter folder and repo name.
pub fn is_in_place(rel: &str, name: &str, owner: Option<&str>) -> bool {
    let Some((letter, folder)) = rel.split_once('/') else {
        return false;
    };
    !folder.contains('/')
        && letter == letter_for(name).to_string()
        && matches_name(folder, name, owner)
}

/// Picks a free folder, accounting for on-disk entries and lowercase reserved paths.
/// GitHub collisions use `<name>+<owner>` before adding a numbered suffix.
pub fn assign_path(
    root: &Path,
    taken: &HashSet<String>,
    name: &str,
    owner: Option<&str>,
) -> String {
    let letter = letter_for(name);
    let prefix = format!("{letter}/");
    let on_disk: HashSet<_> = std::fs::read_dir(root.join(letter.to_string()))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
        .collect();
    let is_taken = |folder: &str| {
        let lower = folder.to_lowercase();
        on_disk.contains(&lower) || taken.contains(&format!("{prefix}{lower}"))
    };
    let base = if let Some(owner) = owner {
        let has_same_name = |folder: &str| {
            let (base, _) = split_suffix(folder);
            let repo = base.split_once('+').map_or(base, |(repo, _)| repo);
            repo.eq_ignore_ascii_case(name)
        };
        // Keep using owner-qualified names even after the first clone has been renamed.
        if is_taken(name)
            || on_disk.iter().any(|folder| has_same_name(folder))
            || taken
                .iter()
                .any(|path| path.strip_prefix(&prefix).is_some_and(has_same_name))
        {
            format!("{name}+{owner}")
        } else {
            name.to_owned()
        }
    } else {
        name.to_owned()
    };
    if !is_taken(&base) {
        return format!("{prefix}{base}");
    }
    let suffix = (2..)
        .find(|n| !is_taken(&format!("{base}~{n}")))
        .expect("some suffix is free");
    format!("{prefix}{base}~{suffix}")
}

/// Whether a folder directly under the clone root is a letter folder (one ASCII letter, digit or `_`).
pub fn is_letter_folder(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some(c), None) if c.is_ascii_alphanumeric() || c == '_'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters() {
        assert_eq!(letter_for("react"), 'r');
        assert_eq!(letter_for("React"), 'r');
        assert_eq!(letter_for("3d-engine"), '3');
        assert_eq!(letter_for(".github"), '_');
        assert_eq!(letter_for("_private"), '_');
        assert_eq!(letter_for("-dash"), '_');
        assert_eq!(letter_for(""), '_');
    }

    #[test]
    fn suffixes() {
        assert_eq!(split_suffix("react"), ("react", None));
        assert_eq!(split_suffix("react~2"), ("react", Some(2)));
        assert_eq!(split_suffix("react~13"), ("react", Some(13)));
        assert_eq!(split_suffix("react~1"), ("react~1", None));
        assert_eq!(split_suffix("react~"), ("react~", None));
        assert_eq!(split_suffix("react~x"), ("react~x", None));
        assert_eq!(split_suffix("~2"), ("~2", None));
    }

    #[test]
    fn expected_paths() {
        assert_eq!(expected_path("react"), "r/react");
        assert_eq!(expected_path(".github"), "_/.github");
    }

    #[test]
    fn in_place() {
        assert!(is_in_place("r/react", "react", None));
        assert!(is_in_place("r/react~2", "react", Some("meta")));
        assert!(is_in_place("r/React", "react", None));
        assert!(is_in_place("_/.github", ".github", None));
        assert!(is_in_place(
            "_/.github+HYPERUPCALL~2",
            ".github",
            Some("hyperupcall")
        ));
        assert!(!is_in_place(
            "_/.github+other",
            ".github",
            Some("hyperupcall")
        ));
        assert!(!is_in_place("react", "react", None));
        assert!(!is_in_place("R/react", "react", None));
        assert!(!is_in_place("x/react", "react", None));
        assert!(!is_in_place("r/react-old", "react", None));
        assert!(!is_in_place("r/sub/react", "react", None));
    }

    #[test]
    fn path_assignment() {
        let path = |name, owner, paths: &[&str]| {
            let taken = paths.iter().map(|path| path.to_string()).collect();
            assign_path(Path::new(""), &taken, name, owner)
        };
        assert_eq!(path("react", None, &[]), "r/react");
        assert_eq!(path("React", None, &["r/react"]), "r/React~2");
        assert_eq!(
            path("react", None, &["r/react", "r/react~2", "r/react~3"]),
            "r/react~4"
        );
        // A real repo called react2 can't collide with a suffix.
        assert_eq!(path("react2", Some("meta"), &["r/react"]), "r/react2");
        assert_eq!(path(".github", Some("hyperupcall"), &[]), "_/.github");
        assert_eq!(
            path(".github", Some("hyperupcall"), &["_/.github"]),
            "_/.github+hyperupcall"
        );
        assert_eq!(
            path(".github", Some("hyperupcall"), &["_/.github+first-owner"]),
            "_/.github+hyperupcall"
        );
    }

    #[test]
    fn existence_ignores_case() {
        let root =
            std::env::temp_dir().join(format!("repository-depot-layout-{}", std::process::id()));
        std::fs::create_dir_all(root.join("r/React")).unwrap();
        std::fs::write(root.join("r/React+Meta"), "occupied").unwrap();
        let path = |name, owner| assign_path(&root, &HashSet::new(), name, owner);
        assert_eq!(path("react", Some("meta")), "r/react+meta~2");
        assert_eq!(path("React", Some("someone")), "r/React+someone");
        assert_eq!(path("react", None), "r/react~2");
        assert_eq!(path("reacts", Some("meta")), "r/reacts");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn letter_folders() {
        assert!(is_letter_folder("r"));
        assert!(is_letter_folder("_"));
        assert!(is_letter_folder("7"));
        assert!(is_letter_folder("R"));
        assert!(!is_letter_folder("rs"));
        assert!(!is_letter_folder(""));
        assert!(!is_letter_folder("."));
    }
}

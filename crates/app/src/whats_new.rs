//! What is new in this version, told once in a card after Wercode updated
//! itself. Before a release the list is made to say what is new in it, or
//! emptied: an empty list shows no card.

use wercode_core::i18n::t;

/// One line for each thing that is new in this version.
pub fn items() -> Vec<&'static str> {
    vec![
        t("Mark a moment before giving an agent a task, then see only what changed since, or take it back"),
        t("Unsaved edits come back after a crash"),
        t("Each command in a terminal is marked: go from one to the next, click to copy its output"),
        t("Amend the last commit, or stash changes and bring them back"),
        t("The file tree can show ignored files, such as .env"),
    ]
}

/// The page of this version's release.
pub fn release_page() -> String {
    format!("{}/releases/tag/v{}", wercode_core::update::REPO_URL, env!("CARGO_PKG_VERSION"))
}

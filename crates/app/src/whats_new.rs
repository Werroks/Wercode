//! What is new in this version, told once in a card after Wercode updated
//! itself. Before a release the list is made to say what is new in it, or
//! emptied: an empty list shows no card.

use wercode_core::i18n::t;

/// One line for each thing that is new in this version.
pub fn items() -> Vec<&'static str> {
    vec![
        t("A blue dot on a terminal tab when the agent in it is done or waits for you"),
        t("New tabs and splits start in the shell's folder in cmd, Git Bash and on macOS"),
        t("Typing exit in the last terminal closes the window"),
        t("Paths with spaces in them are links too, such as the folder in a PowerShell prompt"),
        t("A selection dragged past the top or the bottom of a terminal scrolls its output"),
    ]
}

/// The page of this version's release.
pub fn release_page() -> String {
    format!("{}/releases/tag/v{}", wercode_core::update::REPO_URL, env!("CARGO_PKG_VERSION"))
}

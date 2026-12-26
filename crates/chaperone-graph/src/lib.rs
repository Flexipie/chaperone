//! A repo's pipeline profile as its base branch holds it (`[tests]`,
//! `[smoke]`, `[pr]`, `[diff] code`, companions, `[cases]`), for the checks the CLI
//! runs, and the path globs those tables use. Reads git, never the ledger.

mod entry;
mod worktree;

pub use entry::glob;
pub use worktree::{
    BaseCode, BaseTests, ClaudeTools, Companion, Deploy, Error, PrRules, REPO_PROFILE, Required,
    Rerun, ReviewNotes, RiskRules, Tests, case_catalogue, claude_tools, cleans_up, code_globs,
    commands_in, declares, pr_rules, profile_text, review_notes,
};

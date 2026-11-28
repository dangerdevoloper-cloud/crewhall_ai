//! `crewhall brief new|lint`. Owner: Cole.

use anyhow::{Context, Result, bail};
use std::fs;
use std::path::PathBuf;

use crate::cli::BriefCmd;
use crate::core::id_from_name;
use crate::ctx::Ctx;
use crate::store;

/// The brief template (SUPERVISOR-PLAYBOOK section 4); `init` copies it to `crew/brief-template.md`.
pub const TEMPLATE: &str = include_str!("../templates/brief-template.md");

/// Every brief needs these sections, matched by heading prefix (`## What to build (settled; …)`).
const SECTIONS: [&str; 6] = [
    "Why",
    "What to build",
    "Rules",
    "Not in scope",
    "Tests first",
    "Done means",
];

pub fn run(ctx: &Ctx, cmd: &BriefCmd) -> Result<()> {
    match cmd {
        BriefCmd::New { task, slug } => println!("{}", new_brief(ctx, task, slug)?.display()),
        BriefCmd::Lint { path } => {
            let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            let problems = lint_text(&text);
            if !problems.is_empty() {
                for p in &problems {
                    println!("{p}");
                }
                bail!("{} is not ready: {} problem(s)", path.display(), problems.len());
            }
            println!("ready");
        }
    }
    Ok(())
}

/// Write `crew/briefs/<task lower>-<slug>.md` from the project's template (the built-in one when it is missing).
pub fn new_brief(ctx: &Ctx, task: &str, slug: &str) -> Result<PathBuf> {
    if task.is_empty() || !task.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("the task id must be letters and digits, e.g. R12: {task:?}");
    }
    if slug.is_empty() || id_from_name(slug) != slug {
        bail!("the slug must be lower-case letters, digits and '-': {slug:?}");
    }
    let lower = task.to_lowercase();
    let path = ctx.briefs_dir().join(format!("{lower}-{slug}.md"));
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    let own = ctx.crew.join("brief-template.md");
    let template = if own.exists() {
        fs::read_to_string(&own).with_context(|| format!("reading {}", own.display()))?
    } else {
        TEMPLATE.to_string()
    };
    let text = template
        .replace("R<n>", &task.to_uppercase())
        .replace("r<n>", &lower)
        .replace("<slug>", slug)
        .replace("<date>", &chrono::Local::now().format("%Y-%m-%d").to_string());
    store::write_atomic(&path, text.as_bytes())?;
    Ok(path)
}

/// Problems that stop a brief from being assigned; empty means ready.
pub fn lint_text(text: &str) -> Vec<String> {
    let mut problems = vec![];
    let title = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let titled = title
        .strip_prefix("# ")
        .and_then(|t| t.split_once(": "))
        .is_some_and(|(task, rest)| !task.is_empty() && !task.contains(' ') && !rest.trim().is_empty());
    if !titled {
        problems.push("the first line must be the title `# <task>: <what the user gets>`".to_string());
    }
    for name in SECTIONS {
        match section(text, name) {
            None => problems.push(format!("missing section `## {name}`")),
            Some(body) if !body.iter().any(|l| is_content(l)) => {
                problems.push(format!("section `## {name}` has only template placeholders"))
            }
            Some(_) => {}
        }
    }
    problems
}

/// The lines under the first `## <name>` heading, up to the next `## ` heading.
fn section<'a>(text: &'a str, name: &str) -> Option<Vec<&'a str>> {
    let mut lines = text.lines();
    lines.find(|l| {
        l.strip_prefix("## ")
            .is_some_and(|h| h.trim_end() == name || h.starts_with(&format!("{name} ")))
    })?;
    Some(lines.take_while(|l| !l.starts_with("## ")).collect())
}

/// Text a person wrote: not blank, not a whole-line `<…>` placeholder, not a line copied from the template.
fn is_content(line: &str) -> bool {
    let l = line.trim();
    let bare = l.strip_prefix("- ").unwrap_or(l);
    let placeholder = bare.starts_with('<') && bare.ends_with('>');
    !l.is_empty() && !placeholder && !TEMPLATE.lines().any(|t| t.trim() == l)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::env;
    use std::fs;

    fn filled() -> String {
        "# R9: Workers can be renamed (owner call 2026-11-29)\n\n\
         Owner: Ava. Branch `feat/r9-rename` from current main.\n\n\
         ## Why\nPeople rename workers; today the name is fixed in `<path>`.\n\n\
         ## What to build (settled; do not redesign)\n- `crewhall crew rename <old> <new>`.\n\n\
         ## Rules\n- The id never changes.\n\n\
         ## Not in scope\n- The inbox.\n\n\
         ## Tests first\n- Rename keeps the id.\n\n\
         ## Done means\n- The gate exits 0.\n- Hand over as the protocol says.\n"
            .to_string()
    }

    #[test]
    fn the_untouched_template_fails_once_per_placeholder_section() {
        let problems = lint_text(TEMPLATE);
        assert_eq!(problems.len(), 6, "{problems:?}");
        for s in SECTIONS {
            let n = problems.iter().filter(|p| p.contains(&format!("## {s}`"))).count();
            assert_eq!(n, 1, "{s}: {problems:?}");
        }
    }

    #[test]
    fn a_filled_brief_is_ready() {
        assert_eq!(lint_text(&filled()), Vec::<String>::new());
    }

    #[test]
    fn a_missing_not_in_scope_is_named() {
        let text = filled().replace("## Not in scope\n- The inbox.\n\n", "");
        let problems = lint_text(&text);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("## Not in scope"), "{problems:?}");
    }

    #[test]
    fn a_missing_title_is_named() {
        let text = filled().replace("# R9: Workers can be renamed (owner call 2026-11-29)\n", "Workers\n");
        let problems = lint_text(&text);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("title"), "{problems:?}");
    }

    #[test]
    fn this_projects_briefs_are_ready() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("crew/briefs");
        for n in [
            "r1-guard-claims-hook",
            "r2-gate-merge",
            "r3-init-crew-brief",
            "r4-tasks-inbox-status",
        ] {
            let text = fs::read_to_string(dir.join(format!("{n}.md"))).unwrap();
            assert_eq!(lint_text(&text), Vec::<String>::new(), "{n}");
        }
    }

    #[test]
    fn new_fills_the_task_and_date_and_refuses_a_second_time() {
        let e = env();
        let p = new_brief(&e.ctx, "r7", "rename").unwrap();
        assert_eq!(p, e.ctx.briefs_dir().join("r7-rename.md"));
        let text = fs::read_to_string(&p).unwrap();
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        assert!(text.starts_with(&format!("# R7: <what the user gets, in one line> (<who> call {today})")));
        assert!(text.contains("`<type>/r7-rename`"), "{text}");
        assert!(!text.contains("R<n>") && !text.contains("r<n>") && !text.contains("<date>"));
        assert!(new_brief(&e.ctx, "R7", "rename").is_err());
        // The fresh brief is not ready until it is filled.
        assert_eq!(lint_text(&text).len(), 6);
    }

    #[test]
    fn new_uses_the_projects_own_template() {
        let e = env();
        fs::write(e.ctx.crew.join("brief-template.md"), "# R<n>: custom (<date>)\n").unwrap();
        let p = new_brief(&e.ctx, "R8", "x").unwrap();
        assert!(fs::read_to_string(p).unwrap().starts_with("# R8: custom ("));
    }

    #[test]
    fn new_refuses_unsafe_names() {
        let e = env();
        assert!(new_brief(&e.ctx, "R8", "../x").is_err());
        assert!(new_brief(&e.ctx, "R 8", "x").is_err());
        assert!(new_brief(&e.ctx, "R8", "").is_err());
    }
}

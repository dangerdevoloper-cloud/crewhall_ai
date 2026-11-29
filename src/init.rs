//! `crewhall init`: create crew/ from templates, detect the gate steps, create the config home. Owner: Cole.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

use crate::brief;
use crate::cli::InitArgs;
use crate::ctx::Ctx;
use crate::model::{GateConfig, GateStep};
use crate::store;

/// `crew/` files written from the templates that `--force` may refresh: (file name, contents).
const TEMPLATE_FILES: [(&str, &str); 3] = [
    ("protocol.md", include_str!("../templates/protocol.md")),
    ("brief-template.md", brief::TEMPLATE),
    (".gitignore", include_str!("../templates/gitignore")),
];

/// `crew/` files that hold the project's memory: created when missing, never overwritten, not even with `--force`
/// (nothing is deleted).
const MEMORY_FILES: [(&str, &str); 5] = [
    ("decisions.md", include_str!("../templates/decisions.md")),
    ("tracker.md", include_str!("../templates/tracker.md")),
    ("now.md", include_str!("../templates/now.md")),
    ("lessons.md", include_str!("../templates/lessons.md")),
    ("crew.toml", include_str!("../templates/crew.toml")),
];

/// Universal files in the config home (D18): created when missing, never overwritten, not even with `--force`.
const HOME_FILES: [(&str, &str); 2] = [
    ("owner.toml", include_str!("../templates/owner.toml")),
    ("lessons.md", include_str!("../templates/lessons.md")),
];

/// The step a repository with no known stack gets: red until the owner writes real steps.
const SETUP_STEP: &str = "echo 'Add your gate steps to crew/gate.toml' >&2; exit 1";

#[derive(Debug, Default)]
pub struct Report {
    pub created: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
    /// Stacks found in the root, e.g. "cargo", "npm".
    pub detected: Vec<String>,
    /// What happened to the main-branch pre-push hook.
    pub hook: String,
}

pub fn run(ctx: &Ctx, args: &InitArgs) -> Result<()> {
    let r = init(ctx, args.force)?;
    let show = |p: &PathBuf| p.strip_prefix(&ctx.root).unwrap_or(p).display().to_string();
    for p in &r.created {
        println!("created  {}", show(p));
    }
    for p in &r.skipped {
        println!("kept     {} (exists)", show(p));
    }
    if r.detected.is_empty() {
        println!("detected nothing: edit crew/gate.toml, its setup step stays red until you do");
    } else {
        println!("detected {}", r.detected.join(", "));
    }
    println!("hook     {}", r.hook);
    Ok(())
}

/// Safe to run twice: an existing file is skipped unless `force`, and the config home is never overwritten.
/// The first draft of the topic index (D5, D14.6): one row per top-level folder git tracks, with its file count,
/// for the conductor to describe in a line each. The conductor opens a topic only when the work needs it.
fn topics_draft(root: &Path) -> String {
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let files = crate::git::run(root, &["ls-files"]).unwrap_or_default();
    for f in files.lines() {
        let top = f.split('/').next().unwrap_or(f);
        if f.contains('/') && !top.starts_with('.') && top != "crew" {
            *counts.entry(top.to_string()).or_default() += 1;
        }
    }
    let mut out = String::from(
        "# Topics\n\nThe map of this project. One line per area: what it is and where to start reading. The conductor\n\
         reads this, then only the area a task needs.\n\n| Area | Files | What it is |\n|---|---|---|\n",
    );
    for (dir, n) in &counts {
        out.push_str(&format!("| `{dir}/` | {n} | |\n"));
    }
    if counts.is_empty() {
        out.push_str("| (no folders yet) | | |\n");
    }
    out
}

pub fn init(ctx: &Ctx, force: bool) -> Result<Report> {
    let mut r = Report::default();
    for dir in [ctx.crew.clone(), ctx.briefs_dir(), ctx.inbox_dir()] {
        if !dir.is_dir() {
            fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            r.created.push(dir);
        }
    }
    for (name, text) in TEMPLATE_FILES {
        write_file(&mut r, &ctx.crew.join(name), text, force)?;
    }
    for (name, text) in MEMORY_FILES {
        write_file(&mut r, &ctx.crew.join(name), text, false)?;
    }
    let settings = toml::to_string_pretty(&crate::model::Settings::default())?;
    write_file(&mut r, &ctx.crew.join("settings.toml"), &settings, false)?;
    write_file(&mut r, &ctx.crew.join("topics.md"), &topics_draft(&ctx.root), false)?;
    let (detected, steps) = detect(&ctx.root)?;
    r.detected = detected;
    // The owner's gate: like the memory files, never reset, not even with `--force`.
    let gate = toml::to_string_pretty(&GateConfig { steps })?;
    write_file(&mut r, &ctx.gate_file(), &gate, false)?;
    for (name, text) in HOME_FILES {
        write_file(&mut r, &ctx.config_home.join(name), text, false)?;
    }
    r.hook = crate::setup::install_pre_push(ctx)?;
    Ok(r)
}

fn write_file(r: &mut Report, path: &Path, text: &str, force: bool) -> Result<()> {
    if path.exists() && !force {
        r.skipped.push(path.to_path_buf());
        return Ok(());
    }
    store::write_atomic(path, text.as_bytes())?;
    r.created.push(path.to_path_buf());
    Ok(())
}

/// The stacks in `root` and their gate steps. A step name already taken by an earlier stack gets the stack as a
/// prefix (`go-test`), because gate logs are named after the step.
fn detect(root: &Path) -> Result<(Vec<String>, Vec<GateStep>)> {
    let mut stacks: Vec<(&str, Vec<(String, String)>)> = vec![];
    let cmd = |name: &str, run: &str| (name.to_string(), run.to_string());
    if root.join("Cargo.toml").exists() {
        stacks.push((
            "cargo",
            vec![
                cmd("fmt", "cargo fmt --check"),
                cmd("clippy", "cargo clippy --all-targets -- -D warnings"),
                cmd("test", "cargo test"),
            ],
        ));
    }
    let pkg = root.join("package.json");
    if pkg.exists() {
        let text = fs::read_to_string(&pkg).with_context(|| format!("reading {}", pkg.display()))?;
        let json: serde_json::Value =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", pkg.display()))?;
        let scripts = &json["scripts"];
        let steps = ["build", "lint", "typecheck", "test"]
            .into_iter()
            .filter(|s| scripts.get(s).is_some())
            .map(|s| cmd(s, &format!("npm run {s}")))
            .collect();
        stacks.push(("npm", steps));
    }
    if root.join("go.mod").exists() {
        stacks.push((
            "go",
            vec![
                cmd("build", "go build ./..."),
                cmd("vet", "go vet ./..."),
                cmd("test", "go test ./..."),
            ],
        ));
    }
    if root.join("pyproject.toml").exists() {
        stacks.push(("python", vec![cmd("test", "python -m pytest")]));
    }

    let mut steps: Vec<GateStep> = vec![];
    for (stack, list) in &stacks {
        for (name, run) in list {
            let name = if steps.iter().any(|s| &s.name == name) {
                format!("{stack}-{name}")
            } else {
                name.clone()
            };
            steps.push(GateStep {
                name,
                run: run.clone(),
                timeout_secs: 1800,
            });
        }
    }
    if steps.is_empty() {
        steps.push(GateStep {
            name: "setup".into(),
            run: SETUP_STEP.into(),
            timeout_secs: 1800,
        });
    }
    Ok((stacks.iter().map(|(s, _)| s.to_string()).collect(), steps))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{load_crew, testing::env};
    use crate::model::GateConfig;
    use crate::store::read_toml;
    use std::fs;

    const CREW_FILES: [&str; 9] = [
        "protocol.md",
        "brief-template.md",
        "decisions.md",
        "tracker.md",
        "now.md",
        "lessons.md",
        "crew.toml",
        ".gitignore",
        "gate.toml",
    ];

    fn steps(ctx: &Ctx) -> Vec<(String, String)> {
        let g: GateConfig = read_toml(&ctx.gate_file()).unwrap();
        g.steps.into_iter().map(|s| (s.name, s.run)).collect()
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn the_topic_index_lists_tracked_top_level_folders() {
        let e = env();
        crate::git::testing::commit_file(&e.ctx.root, "src/a.rs", "a");
        crate::git::testing::commit_file(&e.ctx.root, "src/b.rs", "b");
        crate::git::testing::commit_file(&e.ctx.root, "docs/x.md", "x");
        init(&e.ctx, false).unwrap();
        let t = fs::read_to_string(e.ctx.crew.join("topics.md")).unwrap();
        assert!(t.contains("| `src/` | 2 |"), "{t}");
        assert!(t.contains("| `docs/` | 1 |"), "{t}");
    }

    #[test]
    fn a_fresh_init_creates_every_file_and_folder() {
        let e = env();
        fs::remove_dir_all(&e.ctx.crew).unwrap();
        let r = init(&e.ctx, false).unwrap();
        for f in CREW_FILES {
            assert!(e.ctx.crew.join(f).is_file(), "{f}");
            assert!(r.created.contains(&e.ctx.crew.join(f)), "{f}");
        }
        assert!(e.ctx.briefs_dir().is_dir());
        assert!(e.ctx.inbox_dir().is_dir());
        assert_eq!(fs::read_to_string(e.ctx.crew.join(".gitignore")).unwrap(), ".run/\n");
        assert!(load_crew(&e.ctx).unwrap().workers.is_empty());
        e.ctx.require_init().unwrap();
        assert!(r.skipped.is_empty());
    }

    #[test]
    fn a_cargo_repo_gets_the_three_cargo_steps() {
        let e = env();
        fs::write(e.ctx.root.join("Cargo.toml"), "[package]\n").unwrap();
        let r = init(&e.ctx, false).unwrap();
        assert_eq!(r.detected, vec!["cargo"]);
        assert_eq!(
            steps(&e.ctx),
            pairs(&[
                ("fmt", "cargo fmt --check"),
                ("clippy", "cargo clippy --all-targets -- -D warnings"),
                ("test", "cargo test"),
            ])
        );
    }

    #[test]
    fn package_json_gets_only_the_scripts_it_has() {
        let e = env();
        fs::write(
            e.ctx.root.join("package.json"),
            r#"{"name": "x", "scripts": {"test": "vitest", "lint": "eslint .", "dev": "vite"}}"#,
        )
        .unwrap();
        init(&e.ctx, false).unwrap();
        assert_eq!(
            steps(&e.ctx),
            pairs(&[("lint", "npm run lint"), ("test", "npm run test")])
        );
    }

    #[test]
    fn several_stacks_get_all_their_steps_with_unique_names() {
        let e = env();
        fs::write(e.ctx.root.join("Cargo.toml"), "[package]\n").unwrap();
        fs::write(e.ctx.root.join("go.mod"), "module x\n").unwrap();
        fs::write(e.ctx.root.join("pyproject.toml"), "[project]\n").unwrap();
        let r = init(&e.ctx, false).unwrap();
        assert_eq!(r.detected, vec!["cargo", "go", "python"]);
        assert_eq!(
            steps(&e.ctx),
            pairs(&[
                ("fmt", "cargo fmt --check"),
                ("clippy", "cargo clippy --all-targets -- -D warnings"),
                ("test", "cargo test"),
                ("build", "go build ./..."),
                ("vet", "go vet ./..."),
                ("go-test", "go test ./..."),
                ("python-test", "python -m pytest"),
            ])
        );
    }

    #[test]
    fn an_empty_repo_gets_a_red_setup_step() {
        let e = env();
        let r = init(&e.ctx, false).unwrap();
        assert!(r.detected.is_empty());
        let s = steps(&e.ctx);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].0, "setup");
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(&s[0].1)
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success());
    }

    #[test]
    fn a_second_run_creates_nothing_and_keeps_edits() {
        let e = env();
        init(&e.ctx, false).unwrap();
        fs::write(e.ctx.crew.join("now.md"), "# Now\n\nedited\n").unwrap();
        fs::write(e.ctx.root.join("Cargo.toml"), "[package]\n").unwrap();
        let r = init(&e.ctx, false).unwrap();
        assert!(r.created.is_empty(), "{:?}", r.created);
        assert!(r.skipped.contains(&e.ctx.crew.join("now.md")));
        assert_eq!(
            fs::read_to_string(e.ctx.crew.join("now.md")).unwrap(),
            "# Now\n\nedited\n"
        );
        assert_eq!(steps(&e.ctx)[0].0, "setup");
    }

    #[test]
    fn force_refreshes_templates_but_never_memory_or_the_config_home() {
        let e = env();
        init(&e.ctx, false).unwrap();
        fs::write(e.ctx.crew.join("now.md"), "edited\n").unwrap();
        fs::write(e.ctx.crew.join("protocol.md"), "edited\n").unwrap();
        fs::write(e.ctx.config_home.join("owner.toml"), "language = \"bn\"\n").unwrap();
        fs::write(e.ctx.root.join("Cargo.toml"), "[package]\n").unwrap();
        init(&e.ctx, true).unwrap();
        assert_eq!(fs::read_to_string(e.ctx.crew.join("now.md")).unwrap(), "edited\n");
        assert_ne!(fs::read_to_string(e.ctx.crew.join("protocol.md")).unwrap(), "edited\n");
        assert!(e.ctx.crew.join("settings.toml").exists());
        assert!(e.ctx.crew.join("topics.md").exists());
        assert_eq!(
            fs::read_to_string(e.ctx.config_home.join("owner.toml")).unwrap(),
            "language = \"bn\"\n"
        );
    }

    #[test]
    fn r16_9_force_never_resets_the_owners_gate() {
        let e = env();
        init(&e.ctx, false).unwrap();
        let mine = "[[step]]\nname = \"mine\"\nrun = \"make check\"\ntimeout_secs = 60\n";
        fs::write(e.ctx.gate_file(), mine).unwrap();
        fs::write(e.ctx.root.join("Cargo.toml"), "[package]\n").unwrap();
        let r = init(&e.ctx, true).unwrap();
        assert_eq!(fs::read_to_string(e.ctx.gate_file()).unwrap(), mine);
        assert!(r.skipped.contains(&e.ctx.gate_file()));
        assert!(!r.created.contains(&e.ctx.gate_file()));
        assert_eq!(r.detected, vec!["cargo"]);
    }

    #[test]
    fn the_config_home_is_created_once_and_left_alone() {
        let e = env();
        assert!(e.ctx.config_home.starts_with(e.ctx.root.parent().unwrap()));
        let r = init(&e.ctx, false).unwrap();
        let owner = e.ctx.config_home.join("owner.toml");
        let lessons = e.ctx.config_home.join("lessons.md");
        assert!(r.created.contains(&owner) && r.created.contains(&lessons));
        assert!(fs::read_to_string(&owner).unwrap().contains("language = \"en\""));
        assert!(fs::read_to_string(&owner).unwrap().contains('#'));

        fs::write(&lessons, "my lessons\n").unwrap();
        let r = init(&e.ctx, false).unwrap();
        assert!(r.skipped.contains(&owner) && r.skipped.contains(&lessons));
        assert_eq!(fs::read_to_string(&lessons).unwrap(), "my lessons\n");
    }
}

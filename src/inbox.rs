//! `crewhall inbox list|send|read`. Owner: Dana. Storage helpers are in `core`.

use anyhow::{Result, bail};

use crate::cli::InboxCmd;
use crate::core::{find_worker, load_crew, mark_read, messages_for, post};
use crate::ctx::Ctx;
use crate::model::{Message, MessageKind};

pub fn run(ctx: &Ctx, cmd: &InboxCmd) -> Result<()> {
    match cmd {
        InboxCmd::List { reader, unread } => print!("{}", list_text(ctx, reader, *unread)?),
        InboxCmd::Send {
            from,
            to,
            kind,
            task,
            body,
        } => {
            let kind = match kind.to_lowercase().as_str() {
                "note" => MessageKind::Note,
                "question" => MessageKind::Question,
                "proposal" => MessageKind::Proposal,
                _ => bail!("--kind must be note, question or proposal, not {kind}"),
            };
            let id = post(
                ctx,
                Message {
                    id: String::new(),
                    from: reader_id(ctx, from)?,
                    to: reader_id(ctx, to)?,
                    kind,
                    task: task.clone(),
                    body: body.clone(),
                    handover: None,
                    created: String::new(),
                    read_by: vec![],
                },
            )?;
            println!("{id}");
        }
        InboxCmd::Read { id, reader } => print!("{}", read_text(ctx, id, reader)?),
    }
    Ok(())
}

/// A worker's name or id becomes its id; anything else (`conductor`, `all`) stays as written.
fn reader_id(ctx: &Ctx, who: &str) -> Result<String> {
    let crew = load_crew(ctx)?;
    Ok(find_worker(&crew, who)
        .map(|w| w.id.clone())
        .unwrap_or_else(|| who.to_string()))
}

/// The snake_case name the files use, e.g. `send_back`.
fn kind_name(k: MessageKind) -> String {
    serde_json::to_value(k)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

/// One line per message: id, `*` when unread, from, kind, task, first line of the body.
pub fn list_text(ctx: &Ctx, reader: &str, unread: bool) -> Result<String> {
    let reader = reader_id(ctx, reader)?;
    let msgs = messages_for(ctx, &reader, unread)?;
    if msgs.is_empty() {
        return Ok(format!(
            "no {}messages for {reader}\n",
            if unread { "unread " } else { "" }
        ));
    }
    let mut out = String::new();
    for m in msgs {
        let mark = if m.read_by.contains(&reader) { ' ' } else { '*' };
        let first = m.body.lines().next().unwrap_or("");
        let task = m.task.as_deref().unwrap_or("-");
        out.push_str(&format!(
            "{} {mark} {:<10} {:<9} {task:<5} {first}\n",
            m.id,
            m.from,
            kind_name(m.kind)
        ));
    }
    Ok(out)
}

/// The whole message, hand-over parts labelled, and marks it read for `reader`.
pub fn read_text(ctx: &Ctx, id: &str, reader: &str) -> Result<String> {
    let m = mark_read(ctx, id, &reader_id(ctx, reader)?)?;
    let mut out = format!(
        "{} · {} from {} to {} · task {} · {}\n\n{}\n",
        m.id,
        kind_name(m.kind),
        m.from,
        m.to,
        m.task.as_deref().unwrap_or("-"),
        m.created,
        m.body
    );
    if let Some(h) = &m.handover {
        out.push('\n');
        for (label, text) in [
            ("WHAT", &h.what),
            ("RAN", &h.ran),
            ("NOT RUN", &h.not_run),
            ("FOUND", &h.found),
            ("SHARED", &h.shared),
            ("SCREENS", &h.screens),
        ] {
            out.push_str(&format!("{label}: {text}\n"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{add_worker, env};
    use crate::core::{messages_for, post};
    use crate::model::{Handover, Message, MessageKind};

    fn msg(to: &str, kind: MessageKind, body: &str) -> Message {
        Message {
            id: String::new(),
            from: "conductor".into(),
            to: to.into(),
            kind,
            task: Some("R9".into()),
            body: body.into(),
            handover: None,
            created: String::new(),
            read_by: vec![],
        }
    }

    fn send(ctx: &Ctx, kind: &str) -> Result<()> {
        run(
            ctx,
            &InboxCmd::Send {
                from: "Ava".into(),
                to: "Dana".into(),
                kind: kind.into(),
                task: None,
                body: "Can I touch core?\nDetails here.".into(),
            },
        )
    }

    #[test]
    fn read_marks_read_for_that_reader_only() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        add_worker(&e.ctx, "Dana");
        let id = post(&e.ctx, msg("all", MessageKind::Note, "Gate at noon\nsecond line")).unwrap();

        let list = list_text(&e.ctx, "Dana", true).unwrap();
        assert_eq!(list.lines().count(), 1, "{list}");
        let line = list.lines().next().unwrap();
        assert!(line.starts_with(&id) && line.contains('*'), "{line}");
        assert!(
            line.contains("conductor") && line.contains("note") && line.contains("R9"),
            "{line}"
        );
        assert!(line.contains("Gate at noon") && !line.contains("second line"), "{line}");

        let shown = read_text(&e.ctx, &id, "Dana").unwrap();
        assert!(shown.contains("second line"), "{shown}");
        assert!(messages_for(&e.ctx, "dana", true).unwrap().is_empty());
        assert_eq!(messages_for(&e.ctx, "ava", true).unwrap().len(), 1);
        assert!(!list_text(&e.ctx, "dana", false).unwrap().contains('*'));
        assert!(!list_text(&e.ctx, "Dana", true).unwrap().contains(&id));
        assert!(list_text(&e.ctx, "ava", true).unwrap().contains(&id));
    }

    #[test]
    fn read_labels_the_handover_parts() {
        let e = env();
        let mut m = msg("conductor", MessageKind::Handover, "R9 verified at abc");
        m.handover = Some(Handover {
            sha: "abc".into(),
            what: "built it".into(),
            ran: "12 tests".into(),
            not_run: "nothing".into(),
            found: "a bug".into(),
            shared: "core::post".into(),
            screens: "none".into(),
        });
        let id = post(&e.ctx, m).unwrap();
        let shown = read_text(&e.ctx, &id, "conductor").unwrap();
        for part in [
            "WHAT: built it",
            "RAN: 12 tests",
            "NOT RUN: nothing",
            "FOUND: a bug",
            "SHARED: core::post",
            "SCREENS: none",
        ] {
            assert!(shown.contains(part), "lacks {part}: {shown}");
        }
    }

    #[test]
    fn send_resolves_names_and_takes_only_free_kinds() {
        let e = env();
        add_worker(&e.ctx, "Ava");
        add_worker(&e.ctx, "Dana");
        send(&e.ctx, "question").unwrap();
        let got = messages_for(&e.ctx, "dana", true).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].from.as_str(), got[0].kind), ("ava", MessageKind::Question));
        let err = send(&e.ctx, "assign").unwrap_err();
        assert!(err.to_string().contains("note, question or proposal"), "{err}");
        assert_eq!(messages_for(&e.ctx, "dana", false).unwrap().len(), 1);
    }
}

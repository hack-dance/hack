//! The direct log API returns bounded snapshots without offsets. A visible
//! prefix is a cursor only while both snapshots contain the complete stream.
//! Never infer an overlap from message text or replay a truncated ring.
use super::super::{Buffers, Snapshot};
use crate::authored::{NativeLine, NativeLines};
use std::{collections::BTreeMap, io};

#[derive(Default)]
struct Stream {
    prefix: String,
    // Historical bytes withheld at the end of the first --tail 0 sample.
    skipped: usize,
    lines: NativeLines,
}

#[derive(Default)]
struct Service {
    container: String,
    stdout: Stream,
    stderr: Stream,
}

#[derive(Default)]
pub(super) struct Cursor {
    services: BTreeMap<String, Service>,
    exited: bool,
}

pub(super) enum Item<'a> {
    Log(&'a str, &'static str, NativeLine),
    Restart(&'a str),
}

fn initial(text: &str, tail: u16) -> &str {
    if tail == 0 {
        return "";
    }
    let search = text.strip_suffix('\n').unwrap_or(text);
    match search.rmatch_indices('\n').nth(usize::from(tail) - 1) {
        Some((idx, _)) => &text[idx + 1..],
        None => text,
    }
}

impl Stream {
    fn append(
        &mut self,
        text: &str,
        tail: Option<u16>,
        finished: bool,
        mut emit: impl FnMut(NativeLine) -> io::Result<()>,
    ) -> io::Result<()> {
        // stack logs decodes each response with from_utf8_lossy. A split
        // multibyte character can change the very end on the next read.
        // After confirming exit on the same containers the final
        // replacement characters are part of the log, too.
        let stable = if finished {
            text
        } else {
            text.trim_end_matches('\u{fffd}')
        };
        let offset = match tail {
            // Count lines in the complete sample. An undecided scalar can
            // be the only character on the last line.
            Some(n) => text.len() - initial(text, n).len(),
            None => {
                let rest = text
                    .strip_prefix(&self.prefix)
                    .ok_or(io::ErrorKind::InvalidData)?;
                // Ignore only replacement characters still present from
                // the initial sample. A completed scalar is new output.
                let replacements = rest.len() - rest.trim_start_matches('\u{fffd}').len();
                self.prefix.len() + self.skipped.min(replacements)
            }
        };
        self.skipped = offset.saturating_sub(stable.len());
        let delta = &stable.as_bytes()[offset.min(stable.len())..];
        self.lines.append(delta, None, &mut emit)?;
        self.prefix.clear();
        self.prefix.push_str(stable);
        Ok(())
    }
}

impl Service {
    fn accepts(&self, row: &Buffers, id: &str) -> bool {
        self.container != id
            || (row.stdout.starts_with(&self.stdout.prefix)
                && row.stderr.starts_with(&self.stderr.prefix))
    }
}

impl Cursor {
    pub(super) fn finish(
        &mut self,
        mut emit: impl FnMut(Item<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        for (name, svc) in &mut self.services {
            svc.finish(name, &mut emit)?;
        }
        Ok(())
    }
    pub(super) fn update(
        &mut self,
        snapshot: &Snapshot,
        tail: u16,
        mut emit: impl FnMut(Item<'_>) -> io::Result<()>,
    ) -> io::Result<bool> {
        // Snapshot::read sorts the service names. The start event describes
        // this exact set for the lifetime of the stream.
        if !snapshot.skipped.is_empty()
            || snapshot.services.is_empty()
            || snapshot
                .services
                .windows(2)
                .any(|pair| pair[0].0.service >= pair[1].0.service)
            || (!self.services.is_empty()
                && !self
                    .services
                    .keys()
                    .eq(snapshot.services.iter().map(|(row, _)| &row.service)))
            || snapshot.services.iter().any(|(row, id)| {
                row.stdout_truncated
                    || row.stderr_truncated
                    || row.stdout_dropped_bytes != 0
                    || row.stderr_dropped_bytes != 0
                    || self
                        .services
                        .get(&row.service)
                        .is_some_and(|state| !state.accepts(row, id))
            })
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // An old container and its short-lived replacement can both be
        // stopped. Wait for two observations of the same generation so
        // the final read includes the replacement's buffered output.
        let finished = self.exited
            && snapshot.exited
            && snapshot.services.iter().all(|(row, id)| {
                self.services
                    .get(&row.service)
                    .is_some_and(|s| s.container == *id)
            });
        for (row, id) in &snapshot.services {
            let name = row.service.as_str();
            let state = self.services.entry(name.to_owned()).or_default();
            let mut limit = None;
            if &state.container != id {
                let restart = !state.container.is_empty();
                if restart {
                    state.finish(name, &mut emit)?;
                    emit(Item::Restart(name))?;
                }
                limit = Some(if restart { u16::MAX } else { tail });
                *state = Service {
                    container: id.clone(),
                    ..Default::default()
                };
            }
            state.stdout.append(&row.stdout, limit, finished, |line| {
                emit(Item::Log(name, "stdout", line))
            })?;
            state.stderr.append(&row.stderr, limit, finished, |line| {
                emit(Item::Log(name, "stderr", line))
            })?;
        }
        self.exited = snapshot.exited;
        Ok(finished)
    }
}
impl Service {
    fn finish(
        &mut self,
        name: &str,
        emit: &mut impl FnMut(Item<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        for (stream, state) in [("stdout", &mut self.stdout), ("stderr", &mut self.stderr)] {
            if let Some(line) = state.lines.finish() {
                emit(Item::Log(name, stream, line))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::CLI;
    fn snapshot(id: &str, stdout: &str, stderr: &str) -> Snapshot {
        Snapshot {
            single: true,
            run: "run".into(),
            skipped: Vec::new(),
            exited: false,
            services: vec![(
                Buffers {
                    service: "app".to_owned(),
                    stdout: stdout.to_string(),
                    stderr: stderr.to_string(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_dropped_bytes: 0,
                    stderr_dropped_bytes: 0,
                },
                id.to_owned(),
            )],
        }
    }
    fn record(item: Item<'_>, out: &mut Vec<String>) -> io::Result<()> {
        match item {
            Item::Restart(name) => out.push(format!("restart {name}")),
            Item::Log(_, channel, msg) => out.push(format!("{channel} {}", msg.text)),
        }
        Ok(())
    }
    #[test]
    fn tails_each_stream_once_keeps_repeats_and_handles_split_utf8() {
        let mut state = Cursor::default();
        let mut seen = Vec::new();
        for (out, err) in [
            ("old\na\n", "old\nb"),
            ("old\na\n", "old\nb"),
            ("old\na\na\n\u{fffd}", "old\nb\n"),
            ("old\na\na\n👍\n", "old\nb\n"),
        ] {
            state
                .update(&snapshot("first", out, err), 1, |e| record(e, &mut seen))
                .unwrap();
        }
        assert_eq!(seen, ["stdout a", "stdout a", "stderr b", "stdout 👍"]);
    }
    #[test]
    fn count_the_last_line_before_withholding_an_unfinished_scalar() {
        for (tail, old, next, expected) in [
            (0, "old \u{fffd}", "old \u{fffd}new\n", "stdout new"),
            (0, "old \u{fffd}", "old 🌎\n", "stdout 🌎"),
            (
                0,
                "old \u{fffd}\u{fffd}",
                "old \u{fffd}\u{fffd}🌎\n",
                "stdout 🌎",
            ),
            (
                0,
                "old \u{fffd}",
                "old \u{fffd}\u{fffd}extra\n",
                "stdout \u{fffd}extra",
            ),
            (1, "earlier\n\u{fffd}", "earlier\n🌎\n", "stdout 🌎"),
        ] {
            let mut state = Cursor::default();
            let mut seen = Vec::new();
            for text in [old, old, next, next] {
                state
                    .update(&snapshot("one", text, ""), tail, |e| record(e, &mut seen))
                    .unwrap();
            }
            state.finish(|e| record(e, &mut seen)).unwrap();
            assert_eq!(seen, [expected]);
        }
    }

    #[test]
    fn zero_tail_does_not_replay_a_historical_replacement_on_exit() {
        for already_exited in [false, true] {
            let mut state = Cursor::default();
            let mut last = snapshot("one", "old \u{fffd}", "old \u{fffd}\u{fffd}");
            last.exited = already_exited;
            assert!(!state.update(&last, 0, |_| panic!()).unwrap());
            last.exited = true;
            if !already_exited {
                assert!(!state.update(&last, 0, |_| panic!()).unwrap());
            }
            assert!(state.update(&last, 0, |_| panic!()).unwrap());
            state.finish(|_| panic!()).unwrap();
        }
    }

    #[test]
    fn no_output_after_a_gap_or_rewritten_history() {
        let mut state = Cursor::default();
        state
            .update(&snapshot("one", "prior", "old"), 0, |_| panic!())
            .unwrap();
        let mut truncated = snapshot("one", "prior\nnew\n", "old\n");
        truncated.services[0].0.stderr_truncated = true;
        let mut dropped = snapshot("one", "prior\nnew\n", "old\n");
        dropped.services[0].0.stdout_dropped_bytes = 5;
        for next in [
            snapshot("one", "prior\nnew\n", "different"),
            truncated,
            dropped,
        ] {
            assert_eq!(
                state.update(&next, 0, |_| panic!()).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
    #[test]
    fn validates_the_announced_set_and_every_history_before_emitting() {
        let mut state = Cursor::default();
        let mut both = snapshot("one", "base\n", "");
        both.single = false;
        let mut db = snapshot("two", "", "before\n").services.pop().unwrap();
        db.0.service = "db".into();
        both.services.push(db);
        state.update(&both, 0, |_| panic!()).unwrap();
        both.services[0].0.stdout.push_str("next\n");
        let mut extra = snapshot("three", "", "").services.pop().unwrap();
        extra.0.service = "web".into();
        let reject = |state: &mut Cursor, s: &Snapshot| {
            assert_eq!(
                state.update(s, 0, |_| panic!()).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            )
        };
        both.services.push(extra);
        reject(&mut state, &both);
        both.services.pop();
        both.services[1].0.stderr = "rewritten\n".into();
        reject(&mut state, &both);
        both.services.pop();
        reject(&mut state, &both);
    }

    #[test]
    fn final_read_requires_the_same_containers_and_keeps_a_terminal_replacement_character() {
        let mut state = Cursor::default();
        let mut seen = Vec::new();
        for (id, text, done) in [
            ("one", "old\n", false),
            ("two", "new", false),
            ("two", "new\u{fffd}", true),
        ] {
            let mut stopped = snapshot(id, text, "");
            stopped.exited = true;
            assert_eq!(
                state.update(&stopped, 1, |e| record(e, &mut seen)).unwrap(),
                done
            );
        }
        state.finish(|e| record(e, &mut seen)).unwrap();
        assert_eq!(
            seen,
            ["stdout old", "restart app", "stdout new\u{fffd} [partial]"]
        );
    }

    #[test]
    fn zero_tail_only_applies_at_entry_and_restart_separates_fragments() {
        let mut state = Cursor::default();
        let mut seen = Vec::new();
        for s in [
            snapshot("one", "existing\n", "ignored"),
            snapshot("one", "existing\nsplit", "ignored"),
            snapshot("two", "new\n", "other"),
        ] {
            state.update(&s, 0, |e| record(e, &mut seen)).unwrap();
        }
        state.finish(|e| record(e, &mut seen)).unwrap();
        assert_eq!(
            seen,
            [
                "stdout split [partial]",
                "restart app",
                "stdout new",
                "stderr other [partial]"
            ]
        );
    }
    #[test]
    fn direct_follow_accepts_tui_service_and_bounds() {
        for (args, ok) in [
            (vec!["--tail", "0"], true),
            (vec!["--tail", "1000", "--", "api"], true),
            (vec!["--tail", "1e3"], true),
            (vec!["--tail", "0000"], true),
            (vec!["--tail", "0.1"], false),
            (vec!["--tail", "1001"], false),
            (vec!["--since", "1m"], false),
        ] {
            let args = ["logs", "--follow", "--json"]
                .into_iter()
                .chain(args)
                .map(Into::into)
                .collect::<Vec<_>>();
            let cmd = CLI.parse(&args).unwrap();
            assert!(cmd.follows_logs());
            assert_eq!(super::super::select(&cmd).is_some(), ok);
        }
    }
}

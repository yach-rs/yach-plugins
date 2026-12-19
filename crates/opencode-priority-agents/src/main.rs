mod priority;
mod space;
mod wire;

use std::collections::BTreeSet;
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::thread;

use notify::{RecursiveMode, Watcher};

const COMMAND: &str = "agent-priority.change";

enum Event {
    Input(io::Result<String>),
    Changed,
    End,
}

fn read_input(reader: &mut impl BufRead) -> Option<io::Result<String>> {
    let mut bytes = Vec::new();
    match reader
        .take((wire::MAX_LINE + 1) as u64)
        .read_until(b'\n', &mut bytes)
    {
        Ok(0) => None,
        Ok(_) => Some(String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))),
        Err(error) => Some(Err(error)),
    }
}

fn send_contribution(out: &mut impl Write, session: &str, path: &Path) -> io::Result<()> {
    let (nodes, commands, claims) = space::contribution(path);
    out.write_all(wire::space(session, nodes.as_deref().unwrap_or(&[])).as_bytes())?;
    out.write_all(wire::commands(session, &commands).as_bytes())?;
    out.write_all(wire::claims(session, &claims).as_bytes())?;
    out.flush()
}

fn refresh(out: &mut impl Write, sessions: &BTreeSet<String>, path: &Path) -> io::Result<()> {
    for session in sessions {
        send_contribution(out, session, path)?;
    }
    Ok(())
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let path = priority::priority_path();
    let (tx, rx) = mpsc::channel();
    let input = tx.clone();
    thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        while let Some(line) = read_input(&mut reader) {
            let failed = line.is_err();
            if input.send(Event::Input(line)).is_err() || failed {
                return;
            }
        }
        let _ = input.send(Event::End);
    });

    let watched_path = path.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
        Ok(event)
            if !event.kind.is_access()
                && (event.paths.is_empty() || event.paths.iter().any(|p| p == &watched_path)) =>
        {
            let _ = tx.send(Event::Changed);
        }
        Err(error) => eprintln!("priority watch error: {error}"),
        _ => {}
    })?;
    if let Some(parent) = path.parent()
        && let Err(error) = watcher.watch(parent, RecursiveMode::NonRecursive)
    {
        eprintln!("priority watch unavailable: {error}");
    }

    run_events(&path, rx)?;
    Ok(())
}

fn run_events(path: &Path, events: impl IntoIterator<Item = Event>) -> io::Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut sessions = BTreeSet::new();
    let mut initialized = false;
    for event in events {
        match event {
            Event::End => break,
            Event::Changed if initialized => refresh(&mut out, &sessions, path)?,
            Event::Changed => {}
            Event::Input(line) => {
                match wire::parse_line(&line?).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))? {
                    wire::Incoming::Initialize { protocol } => {
                        out.write_all(
                            wire::ready(
                                "opencode-priority-agents",
                                "OpenCode Priority Agents",
                                &["opencode".into()],
                            )
                            .as_bytes(),
                        )?;
                        out.flush()?;
                        if protocol != wire::PROTOCOL_VERSION {
                            break;
                        }
                        initialized = true;
                    }
                    wire::Incoming::AttachSession { session, harness } if initialized && harness == "opencode" => {
                        sessions.insert(session.clone());
                        send_contribution(&mut out, &session, path)?;
                    }
                    wire::Incoming::DetachSession { session } => {
                        sessions.remove(&session);
                    }
                    wire::Incoming::InvokeCommand {
                        session,
                        command,
                        request,
                    } => {
                        let ok = initialized && sessions.contains(&session) && command == COMMAND;
                        out.write_all(
                            wire::result(request, ok, (!ok).then_some("Unknown session or command"), None).as_bytes(),
                        )?;
                        out.flush()?;
                    }
                    wire::Incoming::InvokeAction {
                        session,
                        action,
                        path: choice,
                        request,
                    } => {
                        let result = if initialized && sessions.contains(&session) && action == COMMAND {
                            match space::resolve_choice(&choice) {
                                Some((category, alias, entry)) => {
                                    priority::promote(path, category, &alias, &entry).map_err(|error| error.to_string())
                                }
                                None => Err("Invalid priority selection".to_owned()),
                            }
                        } else {
                            Err("Unknown session or action".to_owned())
                        };
                        out.write_all(
                            wire::result(request, result.is_ok(), result.as_ref().err().map(String::as_str), None)
                                .as_bytes(),
                        )?;
                        out.flush()?;
                        if result.is_ok() {
                            refresh(&mut out, &sessions, path)?;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
    }
}

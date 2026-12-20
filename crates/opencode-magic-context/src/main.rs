mod commands;
mod discovery;
mod dispatch;
mod events;
#[cfg(test)]
mod fake;
mod notify_map;
mod presenter;
mod publish;
mod recognition;
mod rpc;
#[cfg(test)]
mod scenarios;
mod session;
mod sidebar;
mod sink;
mod snapshot;
mod view;
mod wire;

use events::{Event, EventTx};
use std::{
    io::{self, BufRead, Read},
    sync::mpsc,
    thread,
    time::Duration,
};

fn read_host(mut reader: impl BufRead, tx: EventTx) {
    loop {
        let mut bytes = Vec::new();
        let read = reader
            .by_ref()
            .take((wire::MAX_LINE + 1) as u64)
            .read_until(b'\n', &mut bytes);
        let message = match read {
            Ok(n) if n > 0 && n <= wire::MAX_LINE && bytes.last() == Some(&b'\n') => std::str::from_utf8(&bytes)
                .ok()
                .and_then(|line| wire::parse_line(line).ok()),
            _ => None,
        };
        let Some(message) = message else {
            let _ = tx.send(Event::HostClosed);
            break;
        };
        if tx.send(Event::Host(message)).is_err() {
            break;
        }
    }
}

fn main() {
    let (tx, rx) = mpsc::channel();
    let input = tx.clone();
    thread::spawn(move || read_host(io::stdin().lock(), input));
    events::spawn_ticks(tx.clone(), Duration::from_secs(3), Duration::from_secs(5));
    let env = discovery::Env {
        override_dir: std::env::var_os("MAGIC_CONTEXT_STORAGE_DIR").map(Into::into),
        xdg_data_home: std::env::var_os("XDG_DATA_HOME").map(Into::into),
        home: std::env::var_os("HOME").map(Into::into),
    };
    let storage = discovery::storage_dir(&env);
    let mut handler = session::Hub::new(presenter::MagicPresenter, storage, tx, session::Timeouts::default());
    let stdout = io::stdout();
    let _ = events::run_events(&mut handler, &mut stdout.lock(), rx);
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn invalid_truncated_and_oversized_lines_close_input() {
        let cases = [
            b"not json\n".to_vec(),
            br#"{"type":"initialize","protocol":1}"#.to_vec(),
            vec![b' '; wire::MAX_LINE + 1],
        ];
        for bytes in cases {
            let (tx, rx) = mpsc::channel();
            read_host(io::Cursor::new(bytes), tx);
            assert!(matches!(rx.recv().unwrap(), Event::HostClosed));
            assert!(rx.recv().is_err());
        }
    }

    #[test]
    fn valid_line_then_eof() {
        let (tx, rx) = mpsc::channel();
        read_host(io::Cursor::new(b"{\"type\":\"initialize\",\"protocol\":1}\n"), tx);
        assert!(matches!(
            rx.recv().unwrap(),
            Event::Host(wire::Incoming::Initialize { protocol: 1 })
        ));
        assert!(matches!(rx.recv().unwrap(), Event::HostClosed));
    }
}

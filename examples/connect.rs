//! Connects without a window, for testing: connect <server> [portal|gateway] [hip]
//! Reads one answer per line, such as a username, a password or a gateway number.
use gp_connect::login::{Answer, Event, Options, Secret, run};
use tokio::{
    io::{AsyncBufReadExt, BufReader, stdin},
    sync::mpsc::unbounded_channel,
};
use tokio_util::sync::CancellationToken;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = Options {
        server: args.first().expect("server address").clone(),
        direct: args.iter().any(|arg| arg == "gateway"),
        automatic: args.iter().any(|arg| arg == "auto"),
        hip: args.iter().any(|arg| arg == "hip"),
        ..Default::default()
    };
    let (events, mut events_rx) = unbounded_channel();
    let (answers, answers_rx) = unbounded_channel();
    let cancel = CancellationToken::new();
    tokio::spawn(run(options, events, answers_rx, cancel.clone()));
    let mut lines = BufReader::new(stdin()).lines();
    while let Some(event) = events_rx.recv().await {
        println!("{event:?}");
        let count = match &event {
            Event::Fields { fields, .. } => fields.len(),
            Event::Gateways { choose: true, .. } => 1,
            Event::Finished(result) => std::process::exit(result.is_err() as i32),
            _ => 0,
        };
        let mut values = vec![];
        for _ in 0..count {
            match lines.next_line().await {
                Ok(Some(line)) => values.push(line),
                _ => cancel.cancel(),
            }
        }
        if matches!(event, Event::Fields { .. }) {
            let _ = answers.send(Answer::Fields(values.into_iter().map(Secret).collect()));
        } else if let Some(index) = values.first().and_then(|line| line.parse().ok()) {
            let _ = answers.send(Answer::Gateway(index));
        }
    }
}

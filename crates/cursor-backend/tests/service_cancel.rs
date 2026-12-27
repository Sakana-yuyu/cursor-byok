use cursor_backend::broker::{Broker, Opening, Phase, Status};
use cursor_backend::history::HistoryEntry;
use cursor_backend::service_cancel::*;

#[derive(Default)]
struct Rec {
    log: Vec<String>,
    checkpoint: bool,
    execs: Vec<PendingExec>,
    queued: Option<Result<(), String>>,
    append_fails: bool,
    entry: Option<HistoryEntry>,
}

impl Effects for Rec {
    fn cancel_queued_run(&mut self, _: &CancelIntent) -> Option<Result<(), String>> {
        self.log.push("queued".into());
        self.queued.clone()
    }
    fn background_follow_up_delegations(&mut self) {
        self.log.push("background".into());
    }
    fn cancel_stream_delegations(&mut self) {
        self.log.push("cancel_delegations".into());
    }
    fn has_checkpoint(&mut self) -> bool {
        self.checkpoint
    }
    fn pending_execs(&mut self) -> Vec<PendingExec> {
        self.execs.clone()
    }
    fn clear_pending(&mut self) {
        self.log.push("clear".into());
    }
    fn append_entry(&mut self, entry: HistoryEntry) -> Result<(), String> {
        self.log.push("append".into());
        self.entry = Some(entry);
        if self.append_fails {
            Err("boom".into())
        } else {
            Ok(())
        }
    }
    fn close_pending_interactions(&mut self, reason: &str) {
        self.log.push(format!("close:{reason}"));
    }
    fn cancel_subagent(&mut self, id: &str, follow_up: bool) {
        self.log.push(format!("subagent:{id}:{follow_up}"));
    }
    fn publish_exec_abort(&mut self, exec: &PendingExec) {
        self.log.push(format!("abort:{}", exec.exec_id));
    }
    fn publish_checkpoint_cancel(&mut self, m: &str) -> Result<(), String> {
        self.log.push(format!("cp_cancel:{m}"));
        Ok(())
    }
    fn flush_checkpoint(&mut self) {
        self.log.push("flush".into());
    }
    fn publish_turn_ended(&mut self) {
        self.log.push("turn_ended".into());
    }
    fn drain_run_queue(&mut self) {
        self.log.push("drain".into());
    }
}

fn exec(id: &str, kind: &'static str, state: &str) -> PendingExec {
    PendingExec {
        message_id: 0,
        exec_id: id.into(),
        kind,
        stream_state: state.into(),
        ..PendingExec::default()
    }
}

fn broker() -> Broker {
    let b = Broker::new();
    let mut o = Opening::new("r1");
    o.conversation_id = "c1";
    o.turn_seq = 7;
    b.open(o).unwrap();
    b
}

fn intent(reason: &str, status: &str) -> CancelIntent {
    CancelIntent {
        request_id: "r1".into(),
        reason: reason.into(),
        terminal_status: status.into(),
    }
}

#[tokio::test]
async fn unknown_request() {
    let b = Broker::new();
    let mut e = Rec::default();
    assert_eq!(
        handle_cancel(&b, &mut e, &intent("", "")),
        Err("request is not active: r1".into())
    );
    assert_eq!(e.log, ["queued"]);
    let mut e = Rec {
        queued: Some(Err("q".into())),
        ..Rec::default()
    };
    assert_eq!(handle_cancel(&b, &mut e, &intent("", "")), Err("q".into()));
    let mut e = Rec {
        queued: Some(Ok(())),
        ..Rec::default()
    };
    assert_eq!(handle_cancel(&b, &mut e, &intent("", "")), Ok(()));
}

#[tokio::test]
async fn without_checkpoint_ends_the_stream() {
    let b = broker();
    let mut e = Rec {
        execs: vec![
            exec("a", "shell", ""),
            exec("b", "subagent", ""),
            exec("c", "delegation_aggregate", ""),
            exec("d", "shell", "backgrounded"),
        ],
        ..Rec::default()
    };
    assert_eq!(handle_cancel(&b, &mut e, &intent("", "")), Ok(()));
    assert_eq!(
        e.log,
        [
            "cancel_delegations",
            "abort:a",
            "subagent:b:false",
            "abort:b",
            "clear",
            "turn_ended",
            "drain"
        ]
    );
    assert_eq!(
        b.with("r1", |s| (s.status, s.phase)),
        Some((Status::Canceled, Phase::Canceled))
    );
}

#[tokio::test]
async fn with_checkpoint_writes_history_first() {
    let b = broker();
    let mut e = Rec {
        checkpoint: true,
        execs: vec![exec("a", "shell", "")],
        ..Rec::default()
    };
    assert_eq!(
        handle_cancel(&b, &mut e, &intent("new_message_submitted", "")),
        Ok(())
    );
    assert_eq!(
        e.log,
        [
            "background",
            "append",
            "close:new_message_submitted",
            "abort:a",
            "clear",
            "cp_cancel:new_message_submitted",
            "flush"
        ]
    );
    assert_eq!(e.entry.as_ref().unwrap().turn_seq, 7);
    // The stream is left for the checkpoint path to finish.
    assert_eq!(b.with("r1", |s| s.status), Some(Status::Created));
}

#[tokio::test]
async fn interrupted_and_append_failure() {
    let b = broker();
    let mut e = Rec {
        checkpoint: true,
        ..Rec::default()
    };
    handle_cancel(&b, &mut e, &intent("gone", " interrupted ")).unwrap();
    let raw = e.entry.unwrap().payload.unwrap();
    assert!(raw.get().contains("interrupted"), "{}", raw.get());
    let b = broker();
    let mut e = Rec {
        checkpoint: true,
        append_fails: true,
        ..Rec::default()
    };
    assert_eq!(
        handle_cancel(&b, &mut e, &intent("", "")),
        Err("boom".into())
    );
    assert_eq!(e.log, ["cancel_delegations", "append"]);
}

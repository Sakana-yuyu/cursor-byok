use cursor_backend::service_run::*;

#[derive(Default)]
struct Rec {
    log: Vec<&'static str>,
    reuse: bool,
    prewarm: bool,
    fail_at: Option<&'static str>,
}

impl Rec {
    fn step(&mut self, name: &'static str) -> Result<(), String> {
        self.log.push(name);
        if self.fail_at == Some(name) {
            Err(name.into())
        } else {
            Ok(())
        }
    }
}

impl Effects for Rec {
    fn prepare_stream_for_forced_turn(&mut self) -> Result<(), String> {
        self.step("forced")
    }
    fn should_reuse_active_run(&mut self) -> bool {
        self.log.push("reuse?");
        self.reuse
    }
    fn prepare_turn(&mut self) -> Result<Prepared, String> {
        self.step("prepare")?;
        Ok(Prepared {
            persist: Persist::Save,
        })
    }
    fn persist(&mut self, how: Persist) -> Result<(), String> {
        assert_eq!(how, Persist::Save);
        self.step("persist")
    }
    fn open_stream(&mut self) -> Result<(), String> {
        self.step("open")
    }
    fn replace_checkpoint(&mut self) -> Result<(), String> {
        self.step("replace_cp")
    }
    fn reset_turn_state(&mut self) {
        self.log.push("reset");
    }
    fn publish_checkpoint_force(&mut self) -> Result<(), String> {
        self.step("publish_cp")
    }
    fn is_prewarm(&mut self) -> bool {
        self.prewarm
    }
    fn request_provider_start(&mut self) -> Result<(), String> {
        self.step("start")
    }
}

#[test]
fn full_run_order() {
    let mut e = Rec::default();
    assert_eq!(handle_run(&mut e), Ok(Outcome::Started));
    assert_eq!(
        e.log,
        [
            "forced",
            "reuse?",
            "prepare",
            "persist",
            "open",
            "replace_cp",
            "reset",
            "publish_cp",
            "start"
        ]
    );
}

#[test]
fn reuse_and_prewarm() {
    let mut e = Rec {
        reuse: true,
        ..Rec::default()
    };
    assert_eq!(handle_run(&mut e), Ok(Outcome::Reused));
    assert_eq!(e.log, ["forced", "reuse?"]);
    let mut e = Rec {
        prewarm: true,
        ..Rec::default()
    };
    assert_eq!(handle_run(&mut e), Ok(Outcome::Prewarmed));
    assert!(!e.log.contains(&"start"));
}

#[test]
fn every_failure_stops_the_run() {
    for at in [
        "forced",
        "prepare",
        "persist",
        "open",
        "replace_cp",
        "publish_cp",
        "start",
    ] {
        let mut e = Rec {
            fail_at: Some(at),
            ..Rec::default()
        };
        assert_eq!(handle_run(&mut e), Err(at.to_string()));
        assert_eq!(*e.log.last().unwrap(), at);
    }
}

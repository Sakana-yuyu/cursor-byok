//! A stream's mailbox, written out from Go's stream actor.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cursor_backend::actor::{Actor, Handler, Interrupted, MAILBOX_CAPACITY, PostError};
use futures_util::future::BoxFuture;
use tokio::sync::Notify;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Note(&'static str),
    Fail(&'static str),
    Stop,
    Hold,
    Panic,
}

#[derive(Default)]
struct Log {
    done: Vec<&'static str>,
    failed: Vec<&'static str>,
}

struct Recorder {
    log: Arc<Mutex<Log>>,
    stopped: bool,
    release: Arc<Notify>,
}

impl Handler<Command, &'static str> for Recorder {
    fn handle(&mut self, command: Command) -> BoxFuture<'_, Result<(), &'static str>> {
        Box::pin(async move {
            match command {
                Command::Note(name) => {
                    self.log.lock().unwrap().done.push(name);
                    Ok(())
                }
                Command::Fail(why) => Err(why),
                Command::Stop => {
                    self.stopped = true;
                    Ok(())
                }
                Command::Hold => {
                    self.release.notified().await;
                    Ok(())
                }
                Command::Panic => panic!("boom"),
            }
        })
    }

    fn finished(&mut self) -> bool {
        self.stopped
    }

    fn failed(&mut self, error: &'static str) -> BoxFuture<'_, ()> {
        Box::pin(async move { self.log.lock().unwrap().failed.push(error) })
    }
}

fn start() -> (Actor<Command, &'static str>, Arc<Mutex<Log>>, Arc<Notify>) {
    let log = Arc::new(Mutex::new(Log::default()));
    let release = Arc::new(Notify::new());
    let actor = Actor::spawn(Recorder {
        log: Arc::clone(&log),
        stopped: false,
        release: Arc::clone(&release),
    });
    (actor, log, release)
}

#[tokio::test]
async fn commands_are_done_in_the_order_they_were_posted() {
    let (actor, log, _) = start();
    actor.post(Command::Note("a")).await.unwrap();
    actor.post(Command::Note("b")).await.unwrap();
    actor.post_wait(Command::Note("c")).await.unwrap();
    assert_eq!(log.lock().unwrap().done, ["a", "b", "c"]);
}

#[tokio::test]
async fn whoever_waits_gets_the_error_and_it_is_not_reported_twice() {
    let (actor, log, _) = start();
    let result = actor.post_wait(Command::Fail("bad")).await;
    assert_eq!(result, Err(PostError::Failed("bad")));
    assert!(log.lock().unwrap().failed.is_empty());
}

#[tokio::test]
async fn an_error_nobody_waits_for_is_reported() {
    let (actor, log, _) = start();
    actor.post(Command::Fail("lost")).await.unwrap();
    actor.post_wait(Command::Note("after")).await.unwrap();
    assert_eq!(log.lock().unwrap().failed, ["lost"]);
    assert_eq!(log.lock().unwrap().done, ["after"], "and it goes on");
}

#[tokio::test]
async fn a_finished_actor_takes_no_more() {
    let (actor, log, _) = start();
    actor.post_wait(Command::Stop).await.unwrap();
    tokio::task::yield_now().await;
    assert!(actor.is_done());
    assert_eq!(actor.post(Command::Note("late")).await, Err(Interrupted));
    assert_eq!(
        actor.post_wait(Command::Note("late")).await,
        Err(PostError::Interrupted)
    );
    assert!(log.lock().unwrap().done.is_empty());
    assert_eq!(Interrupted.to_string(), "provider loop interrupted");
}

#[tokio::test]
async fn a_command_posted_as_the_actor_stops_tells_the_poster_to_stop() {
    let (actor, _, release) = start();
    actor.post(Command::Hold).await.unwrap();
    actor.post(Command::Stop).await.unwrap();
    release.notify_one();
    // The actor stops after Stop: what is posted after it fails, one way or
    // the other.
    for _ in 0..50 {
        if actor.is_done() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(actor.is_done());
    assert_eq!(actor.post(Command::Note("x")).await, Err(Interrupted));
}

#[tokio::test]
async fn a_full_mailbox_makes_the_poster_wait() {
    let (actor, log, release) = start();
    actor.post(Command::Hold).await.unwrap();
    // The first is taken at once; the mailbox holds the next 128.
    for _ in 0..MAILBOX_CAPACITY {
        actor.post(Command::Note("q")).await.unwrap();
    }
    let blocked = tokio::time::timeout(
        Duration::from_millis(100),
        actor.post(Command::Note("one more")),
    )
    .await;
    assert!(blocked.is_err(), "the 130th waits for room");
    release.notify_one();
    actor.post_wait(Command::Note("end")).await.unwrap();
    assert_eq!(log.lock().unwrap().done.len(), MAILBOX_CAPACITY + 1);
}

#[tokio::test]
async fn a_command_that_panics_ends_the_actor_and_frees_who_waits() {
    let (actor, _, _) = start();
    let result = actor.post_wait(Command::Panic).await;
    assert_eq!(result, Err(PostError::Interrupted));
    assert!(actor.is_done());
}

#[tokio::test]
async fn the_mailbox_holds_a_hundred_and_twenty_eight() {
    assert_eq!(MAILBOX_CAPACITY, 128);
}

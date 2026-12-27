//! A stream's mailbox: everything that happens to a turn is done one thing
//! at a time, in the order it was posted (Go `ensureStreamActor`,
//! `postStreamCommandWait`, `postStreamCommandAsync`, `runStreamActor`).

use futures_util::future::BoxFuture;
use tokio::sync::{mpsc, oneshot, watch};

/// How many commands wait for the actor at most.
pub const MAILBOX_CAPACITY: usize = 128;

/// The actor has stopped, or stops before the command is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("provider loop interrupted")]
pub struct Interrupted;

/// What the actor does with its commands.
pub trait Handler<C, E>: Send + 'static {
    /// Does one command.
    fn handle(&mut self, command: C) -> BoxFuture<'_, Result<(), E>>;

    /// Whether the actor is done once this command is: asked after every
    /// command.
    fn finished(&mut self) -> bool;

    /// A command nobody waits for failed.
    fn failed(&mut self, error: E) -> BoxFuture<'_, ()>;
}

struct Envelope<C, E> {
    command: C,
    reply: Option<oneshot::Sender<Result<(), E>>>,
}

/// Says the actor is over when dropped, however it ends.
struct Done(watch::Sender<bool>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

/// The way to an actor.
pub struct Actor<C, E> {
    mailbox: mpsc::Sender<Envelope<C, E>>,
    done: watch::Receiver<bool>,
}

impl<C, E> Clone for Actor<C, E> {
    fn clone(&self) -> Self {
        Self {
            mailbox: self.mailbox.clone(),
            done: self.done.clone(),
        }
    }
}

impl<C: Send + 'static, E: Send + 'static> Actor<C, E> {
    /// Starts an actor on the current runtime.
    pub fn spawn(mut handler: impl Handler<C, E>) -> Self {
        let (mailbox, mut inbox) = mpsc::channel::<Envelope<C, E>>(MAILBOX_CAPACITY);
        let (done_tx, done) = watch::channel(false);
        tokio::spawn(async move {
            let _done = Done(done_tx);
            while let Some(Envelope { command, reply }) = inbox.recv().await {
                let result = handler.handle(command).await;
                match (reply, result) {
                    (Some(reply), result) => {
                        // Whoever waited may have stopped waiting.
                        let _ = reply.send(result);
                    }
                    (None, Err(error)) => handler.failed(error).await,
                    (None, Ok(())) => {}
                }
                if handler.finished() {
                    return;
                }
            }
        });
        Self { mailbox, done }
    }

    /// Whether the actor has stopped.
    pub fn is_done(&self) -> bool {
        *self.done.borrow()
    }

    /// Posts a command and waits until it has been done, with what it
    /// returned. A stopped actor drops what it was sent, which is how a
    /// waiting poster learns of it.
    pub async fn post_wait(&self, command: C) -> Result<(), PostError<E>> {
        let (reply, answer) = oneshot::channel();
        let envelope = Envelope {
            command,
            reply: Some(reply),
        };
        if self.mailbox.send(envelope).await.is_err() {
            return Err(PostError::Interrupted);
        }
        match answer.await {
            Ok(result) => result.map_err(PostError::Failed),
            Err(_) => Err(PostError::Interrupted),
        }
    }

    /// Posts a command without waiting for it. Fails if the actor has stopped,
    /// or stops straight away, so that whoever posts stops feeding it.
    pub async fn post(&self, command: C) -> Result<(), Interrupted> {
        let envelope = Envelope {
            command,
            reply: None,
        };
        if self.mailbox.send(envelope).await.is_err() || self.is_done() {
            return Err(Interrupted);
        }
        Ok(())
    }

    /// [`Actor::post`] for a caller that cannot await: the synchronous
    /// tasks a delegation spawns deliver their results through this. The
    /// answer is whether the command was accepted into the mailbox, which
    /// is as much as the poster can know without waiting.
    pub fn try_post(&self, command: C) -> Result<(), Interrupted> {
        let envelope = Envelope {
            command,
            reply: None,
        };
        if self.mailbox.try_send(envelope).is_err() || self.is_done() {
            return Err(Interrupted);
        }
        Ok(())
    }
}

/// Why a command waited for did not come back with success.
#[derive(Debug, PartialEq, Eq)]
pub enum PostError<E> {
    Interrupted,
    /// The command was done and failed.
    Failed(E),
}

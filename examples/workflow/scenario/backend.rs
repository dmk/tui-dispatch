use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    future::Future,
    io,
    rc::Rc,
    time::Duration,
};

use tokio::sync::oneshot;

use super::{ended, invalid};
use crate::{
    backend::SearchBackend,
    state::{Package, Page, Reply, Request},
};

#[derive(Clone, Default)]
pub(super) struct ScriptedBackend(Rc<RefCell<Requests>>);

#[derive(Default)]
struct Requests {
    pages: Vec<usize>,
    pending: BTreeMap<u64, Pending>,
    cancelled: BTreeSet<u64>,
}

struct Pending {
    reply: oneshot::Sender<Reply>,
    stopped: oneshot::Receiver<bool>,
}

struct Ticket {
    reply: oneshot::Receiver<Reply>,
    stopped: Option<oneshot::Sender<bool>>,
}

impl Ticket {
    async fn receive(mut self) -> Reply {
        let reply = (&mut self.reply)
            .await
            .unwrap_or_else(|_| Err("scripted reply channel closed".into()));
        if let Some(stopped) = self.stopped.take() {
            let _ = stopped.send(false);
        }
        reply
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Some(stopped) = self.stopped.take() {
            let _ = stopped.send(true);
        }
    }
}

impl SearchBackend for ScriptedBackend {
    fn search(&self, request: Request) -> impl Future<Output = Reply> + Send + 'static {
        // Register before spawning so a cancellation before the first poll still drops a ticket.
        let ticket = self.issue(&request);
        ticket.receive()
    }
}

impl ScriptedBackend {
    pub(super) fn cancelled_requests(&self) -> Vec<u64> {
        self.0.borrow().cancelled.iter().copied().collect()
    }

    fn issue(&self, request: &Request) -> Ticket {
        let mut requests = self.0.borrow_mut();
        assert_eq!(request.number, requests.pages.len() as u64 + 1);
        requests.pages.push(request.page);
        let (send_reply, reply) = oneshot::channel();
        let (stopped, receive_stopped) = oneshot::channel();
        requests.pending.insert(
            request.number,
            Pending {
                reply: send_reply,
                stopped: receive_stopped,
            },
        );
        Ticket {
            reply,
            stopped: Some(stopped),
        }
    }

    fn page_number(&self, request: u64) -> io::Result<usize> {
        request
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| self.0.borrow().pages.get(index).copied())
            .ok_or_else(|| invalid(format!("unknown request {request}")))
    }

    pub(super) fn fixture_page(
        &self,
        request: u64,
        names: Vec<String>,
        pages: usize,
    ) -> io::Result<Page> {
        let pages = pages.max(1);
        let number = self.page_number(request)?.min(pages);
        let items = names
            .into_iter()
            .map(|name| Package {
                description: format!("Fixture description for {name}"),
                name,
                version: "1.0.0".into(),
                license: "MIT".into(),
                features: vec!["widgets".into()],
                dependencies: vec!["ratatui 0.30".into()],
            })
            .collect();
        Ok(Page {
            number,
            pages,
            items,
        })
    }

    pub(super) async fn deliver(&self, number: u64, reply: Reply) -> io::Result<Option<Reply>> {
        self.page_number(number)?;
        let pending = self.0.borrow_mut().pending.remove(&number);
        let Some(pending) = pending else {
            // A released late reply exercises the very same completion action and
            // reducer as a managed task, after the task has already been destroyed.
            return Ok(Some(reply));
        };
        let late = pending.reply.send(reply).err();
        if wait_until_stopped(pending.stopped).await? {
            self.0.borrow_mut().cancelled.insert(number);
        }
        Ok(late)
    }

    pub(super) async fn wait_for_cancel(&self, number: u64) -> io::Result<()> {
        let pending = self.0.borrow_mut().pending.remove(&number);
        if let Some(Pending { reply, stopped }) = pending {
            // Keep the reply sender alive until the task drops the pending future.
            // Otherwise closing the channel could make a broken cancellation pass.
            let cancelled = wait_until_stopped(stopped).await?;
            drop(reply);
            if !cancelled {
                return Err(io::Error::other("superseded scripted request completed"));
            }
            self.0.borrow_mut().cancelled.insert(number);
        }
        Ok(())
    }
}

async fn wait_until_stopped(stopped: oneshot::Receiver<bool>) -> io::Result<bool> {
    tokio::time::timeout(Duration::from_secs(5), stopped)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "scripted request did not stop"))?
        .map_err(|_| ended())
}

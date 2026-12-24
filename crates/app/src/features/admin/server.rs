use gpui_kit::{prelude::*, *};
use otterbase_core::{
    Connection, Session,
    admin::{Administration, Terms},
};
use uuid::Uuid;

use crate::state::{State, connections::ConnectionsEvent};

/// What the parts of a tab share: its session on the server, which nothing
/// else uses, so that a slow answer holds nobody up.
pub struct Server {
    pub id: Uuid,
    state: LinkState,
    /// Counts the sessions this had.
    number: u64,
    _subscription: Subscription,
}

enum LinkState {
    /// Why, if it isn't obvious.
    Closed(Option<SharedString>),
    Opening(#[allow(dead_code, reason = "runs while it is kept")] Task<()>),
    Ready(Link),
}

#[derive(Clone)]
pub struct Link {
    pub number: u64,
    pub connection: Connection,
    pub session: Session,
    pub admin: &'static dyn Administration,
}

impl Link {
    pub fn terms(&self) -> Terms {
        self.admin.terms(self.connection.server())
    }
}

impl Server {
    pub fn new(id: Uuid, cx: &mut Context<Self>) -> Self {
        let connections = State::global(cx).connections.clone();
        let subscription = cx.subscribe(&connections, |this: &mut Self, _, event, cx| {
            match event {
                ConnectionsEvent::Closed { id, lost } if *id == this.id => {
                    let was_used = !matches!(this.state, LinkState::Closed(_));
                    this.state = LinkState::Closed(was_used.then(|| match lost {
                        true => "The connection was lost.".into(),
                        false => "The connection was closed.".into(),
                    }));
                }
                // Also after a restart, if something else opened it.
                ConnectionsEvent::Opened(id) if *id == this.id => this.connect(cx),
                ConnectionsEvent::Changed => {}
                _ => return,
            }
            cx.notify();
        });
        let is_open = connections.read(cx).connection(id).is_some();
        let mut this = Self {
            id,
            state: LinkState::Closed(None),
            number: 0,
            _subscription: subscription,
        };
        if is_open {
            this.connect(cx);
        }
        this
    }

    pub fn link(&self) -> Option<&Link> {
        match &self.state {
            LinkState::Ready(link) => Some(link),
            _ => None,
        }
    }

    /// How to speak about it, once it is known.
    pub fn terms(&self) -> Terms {
        let link = self.link();
        link.map_or_else(Terms::default, |link| link.terms())
    }

    pub fn is_opening(&self) -> bool {
        matches!(self.state, LinkState::Opening(_))
    }

    pub fn problem(&self) -> Option<SharedString> {
        match &self.state {
            LinkState::Closed(problem) => problem.clone(),
            _ => None,
        }
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, LinkState::Closed(_)) {
            return;
        }
        let connections = State::global(cx).connections.clone();
        if connections.read(cx).profile(self.id).is_none() {
            self.state = LinkState::Closed(Some("The connection of this tab is gone.".into()));
            return cx.notify();
        }
        let id = self.id;
        self.number += 1;
        let number = self.number;
        self.state = LinkState::Opening(cx.spawn(async move |this, cx| {
            let link = open(id, number, cx).await;
            let _ = this.update(cx, |this, cx| {
                this.state = match link {
                    Ok(link) => LinkState::Ready(link),
                    Err(problem) => LinkState::Closed(Some(problem.into())),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The session doesn't work any more. Opens another one, if the connection
    /// is still there.
    pub fn lost(&mut self, number: u64, cx: &mut Context<Self>) {
        if self.link().is_some_and(|link| link.number == number) {
            self.state = LinkState::Closed(Some("The server ended our session.".into()));
            cx.notify();
        }
    }
}

async fn open(id: Uuid, number: u64, cx: &mut AsyncApp) -> Result<Link, String> {
    const CLOSED: &str = "The connection was closed.";
    let connections = cx.update(|cx| State::global(cx).connections.clone());
    let opened = connections.update(cx, |connections, cx| connections.open(id, cx));
    let connection = opened.recv().await.map_err(|_| CLOSED)?;
    let connection = connection.map_err(|error| error.message)?;
    let Some(admin) = connection.driver().administration() else {
        return Err("Otterbase can't administrate this kind of server yet.".into());
    };
    let session = connection.open_session().recv().await;
    let session = session
        .map_err(|_| CLOSED)?
        .map_err(|error| error.message)?;
    let prepared = admin.prepare(&session).await;
    prepared.map_err(|error| error.message)?;
    Ok(Link {
        number,
        connection,
        session,
        admin,
    })
}

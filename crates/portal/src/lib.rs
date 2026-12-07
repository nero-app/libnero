use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::sync::{Notify, watch};
use wasmtime::Result;
use wasmtime::component::{Accessor, HasData, Resource, ResourceTable, ResourceTableError};

pub use self::generated::nero::*;

mod generated {
    wasmtime::component::bindgen!({
        path: "wit",
        world: "nero:portal/imports",
        imports: { default: trappable },
        with: {
            "wasi:clocks": wasmtime_wasi::p3::bindings::clocks,
            "nero:portal/interaction.progress": crate::Progress,
            "nero:portal/callback.listener": crate::Listener,
        },
        trappable_error_type: {
            "nero:portal/callback.listen-error" => crate::ListenError,
        },
    });
}

pub use self::portal::interaction::{ChoiceItem, SelectionRequest, Severity, TextRequest};

#[async_trait::async_trait]
pub trait Interaction: Send + Sync {
    async fn request_text(&self, request: TextRequest) -> Option<String>;

    async fn request_selection(&self, request: SelectionRequest) -> Option<Vec<u32>>;

    fn notify(&self, severity: Severity, message: String, detail: Option<String>);

    fn begin_progress(
        &self,
        title: String,
        cancellable: bool,
        cancel: Cancel,
    ) -> Option<Box<dyn ProgressHandle>>;
}

pub trait ProgressHandle: Send + Sync {
    fn report(&self, message: Option<String>, percent: Option<u8>);
}

#[async_trait::async_trait]
pub trait Opener: Send + Sync {
    async fn open(&self, uri: &str) -> bool;
}

pub trait CallbackTransport: Send + Sync {
    fn register(&self, delivery: Delivery) -> Result<String, ListenError>;
}

struct CancelState {
    flagged: AtomicBool,
    notify: Notify,
    span: tracing::Span,
}

#[derive(Clone)]
pub struct Cancel(Arc<CancelState>);

impl Cancel {
    pub fn cancel(&self) {
        tracing::debug!(parent: &self.0.span, "progress cancellation requested");
        self.0.flagged.store(true, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }
}

#[derive(Debug)]
pub enum ListenError {
    Unsupported,
    Other(String),
}

impl From<ResourceTableError> for ListenError {
    fn from(err: ResourceTableError) -> Self {
        Self::Other(err.to_string())
    }
}

type Outcome = Option<Result<String, String>>;

pub struct Delivery(watch::Sender<Outcome>, tracing::Span);

impl Delivery {
    pub fn deliver(self, uri: String) {
        if self.0.send(Some(Ok(uri))).is_ok() {
            tracing::debug!(parent: &self.1, "callback delivered");
        } else {
            tracing::debug!(parent: &self.1, "callback listener was dropped before delivery");
        }
    }

    pub fn fail(self, reason: String) {
        tracing::warn!(parent: &self.1, %reason, "callback transport failed");
        let _ = self.0.send(Some(Err(reason)));
    }

    pub fn is_abandoned(&self) -> bool {
        self.0.is_closed()
    }
}

pub struct PortalCtx {
    interaction: Arc<dyn Interaction>,
    opener: Arc<dyn Opener>,
    callbacks: Arc<dyn CallbackTransport>,
}

impl PortalCtx {
    pub fn new(
        interaction: Arc<dyn Interaction>,
        opener: Arc<dyn Opener>,
        callbacks: Arc<dyn CallbackTransport>,
    ) -> Self {
        Self {
            interaction,
            opener,
            callbacks,
        }
    }
}

pub struct Progress {
    handle: Box<dyn ProgressHandle>,
    cancel: Arc<CancelState>,
}

pub struct Listener {
    address: String,
    rx: watch::Receiver<Outcome>,
    deadline: Option<Instant>,
}

pub struct Portal<'a> {
    ctx: &'a PortalCtx,
    table: &'a mut ResourceTable,
}

impl<'a> Portal<'a> {
    pub fn new(ctx: &'a PortalCtx, table: &'a mut ResourceTable) -> Self {
        Self { ctx, table }
    }
}

impl portal::interaction::Host for Portal<'_> {
    #[tracing::instrument(level = "trace", skip(self, message, detail))]
    fn notify(
        &mut self,
        severity: Severity,
        message: String,
        detail: Option<String>,
    ) -> Result<()> {
        self.ctx.interaction.notify(severity, message, detail);
        tracing::trace!("notification submitted");
        Ok(())
    }
}

impl<U> portal::interaction::HostWithStore<U> for HasPortal {
    #[tracing::instrument(level = "trace", skip_all, fields(sensitive = request.sensitive))]
    async fn request_text(
        store: &Accessor<U, Self>,
        request: TextRequest,
    ) -> Result<Option<String>> {
        tracing::trace!("call");
        let interaction = store.with(|mut view| Arc::clone(&view.get().ctx.interaction));
        let answer = interaction.request_text(request).await;
        tracing::trace!(answered = answer.is_some(), "return");
        Ok(answer)
    }

    #[tracing::instrument(
        level = "trace", skip_all,
        fields(choices = request.choices.len(), allow_multiple = request.allow_multiple),
        err(level = "warn")
    )]
    async fn request_selection(
        store: &Accessor<U, Self>,
        request: SelectionRequest,
    ) -> Result<Option<Vec<u32>>> {
        tracing::trace!("call");
        if request.choices.is_empty() {
            wasmtime::bail!("selection requests must contain at least one choice");
        }

        let interaction = store.with(|mut view| Arc::clone(&view.get().ctx.interaction));
        let answer = interaction.request_selection(request).await;
        tracing::trace!(
            answered = answer.is_some(),
            selected = answer.as_ref().map(Vec::len),
            "return"
        );
        Ok(answer)
    }
}

impl portal::interaction::HostProgress for Portal<'_> {
    #[tracing::instrument(
        name = "begin_progress",
        level = "trace",
        skip(self, title),
        fields(progress),
        err(level = "warn")
    )]
    fn new(&mut self, title: String, cancellable: bool) -> Result<Resource<Progress>> {
        tracing::trace!("call");
        let cancel = Arc::new(CancelState {
            flagged: AtomicBool::new(false),
            notify: Notify::new(),
            span: tracing::Span::current(),
        });
        let Some(handle) =
            self.ctx
                .interaction
                .begin_progress(title, cancellable, Cancel(Arc::clone(&cancel)))
        else {
            wasmtime::bail!("progress request was rejected by the host");
        };

        let progress = self.table.push(Progress { handle, cancel })?;
        tracing::Span::current().record("progress", progress.rep());
        tracing::trace!("return");
        Ok(progress)
    }

    #[tracing::instrument(level = "trace", skip(self, this, message), fields(progress = this.rep()), err)]
    fn report(
        &mut self,
        this: Resource<Progress>,
        message: Option<String>,
        percent: Option<u8>,
    ) -> Result<()> {
        self.table.get(&this)?.handle.report(message, percent);
        tracing::trace!("progress updated");
        Ok(())
    }

    #[tracing::instrument(name = "drop_progress", level = "trace", skip_all, fields(progress = this.rep()), err)]
    fn drop(&mut self, this: Resource<Progress>) -> Result<()> {
        self.table.delete(this)?;
        tracing::trace!("progress operation dropped");
        Ok(())
    }
}

impl<U> portal::interaction::HostProgressWithStore<U> for HasPortal {
    #[tracing::instrument(level = "trace", skip_all, fields(progress = this.rep()), err)]
    async fn wait_cancellation(store: &Accessor<U, Self>, this: Resource<Progress>) -> Result<()> {
        let cancel = store.with(|mut view| {
            Ok::<_, wasmtime::Error>(Arc::clone(&view.get().table.get(&this)?.cancel))
        })?;
        loop {
            if cancel.flagged.load(Ordering::SeqCst) {
                return Ok(());
            }
            let notified = cancel.notify.notified();
            if cancel.flagged.load(Ordering::SeqCst) {
                return Ok(());
            }
            notified.await;
        }
    }
}

impl portal::opener::Host for Portal<'_> {}

impl<U> portal::opener::HostWithStore<U> for HasPortal {
    #[tracing::instrument(level = "trace", skip_all, fields(scheme = uri.split_once(':').map(|(scheme, _)| scheme)))]
    async fn open(store: &Accessor<U, Self>, uri: String) -> Result<bool> {
        tracing::trace!("call");
        let opener = store.with(|mut view| Arc::clone(&view.get().ctx.opener));
        let opened = opener.open(&uri).await;
        tracing::trace!(opened, "return");
        Ok(opened)
    }
}

impl portal::callback::Host for Portal<'_> {
    fn convert_listen_error(&mut self, err: ListenError) -> Result<portal::callback::ListenError> {
        Ok(match err {
            ListenError::Unsupported => portal::callback::ListenError::Unsupported,
            ListenError::Other(msg) => portal::callback::ListenError::Other(msg),
        })
    }
}

impl portal::callback::HostListener for Portal<'_> {
    fn address(&mut self, this: Resource<Listener>) -> Result<String> {
        Ok(self.table.get(&this)?.address.clone())
    }

    #[tracing::instrument(name = "drop_listener", level = "trace", skip_all, fields(listener = this.rep()), err)]
    fn drop(&mut self, this: Resource<Listener>) -> Result<()> {
        self.table.delete(this)?;
        tracing::trace!("callback listener dropped");
        Ok(())
    }
}

impl<U> portal::callback::HostListenerWithStore<U> for HasPortal {
    #[tracing::instrument(level = "trace", skip_all, fields(timeout_ns = timeout, listener), err(Debug, level = "debug"))]
    async fn listen(
        store: &Accessor<U, Self>,
        timeout: u64,
    ) -> Result<Resource<Listener>, ListenError> {
        tracing::trace!("call");
        let (tx, rx) = watch::channel(None);
        let callbacks = store.with(|mut view| Arc::clone(&view.get().ctx.callbacks));
        let address = callbacks.register(Delivery(tx, tracing::Span::current()))?;

        let listener = store.with(|mut view| {
            view.get().table.push(Listener {
                address,
                rx,
                deadline: Instant::now().checked_add(Duration::from_nanos(timeout)),
            })
        })?;
        tracing::Span::current().record("listener", listener.rep());
        tracing::trace!("return");
        Ok(listener)
    }

    #[tracing::instrument(level = "trace", skip_all, fields(listener = this.rep()), err)]
    async fn receive(
        store: &Accessor<U, Self>,
        this: Resource<Listener>,
    ) -> Result<Result<String, portal::callback::ReceiveError>> {
        let (mut rx, deadline) = store.with(|mut view| {
            let listener = view.get().table.get(&this)?;
            Ok::<_, wasmtime::Error>((listener.rx.clone(), listener.deadline))
        })?;

        loop {
            if let Some(outcome) = rx.borrow_and_update().clone() {
                return Ok(match outcome {
                    Ok(uri) => {
                        tracing::debug!("callback received");
                        Ok(uri)
                    }
                    Err(reason) => {
                        tracing::debug!("callback listener received a transport failure");
                        Err(portal::callback::ReceiveError::Other(reason))
                    }
                });
            }

            let changed = match deadline {
                Some(deadline) => {
                    match tokio::time::timeout_at(deadline.into(), rx.changed()).await {
                        Ok(res) => res,
                        Err(_) => {
                            tracing::debug!("callback listener expired");
                            return Ok(Err(portal::callback::ReceiveError::Expired));
                        }
                    }
                }
                None => rx.changed().await,
            };

            if changed.is_err() {
                tracing::warn!("callback transport closed without a result");
                return Ok(Err(portal::callback::ReceiveError::Other(
                    "callback transport closed".into(),
                )));
            }
        }
    }
}

pub trait PortalView {
    fn portal(&mut self) -> Portal<'_>;
}

pub fn add_to_linker<T: PortalView + Send + 'static>(
    l: &mut wasmtime::component::Linker<T>,
) -> Result<()> {
    portal::interaction::add_to_linker::<T, HasPortal>(l, T::portal)?;
    portal::opener::add_to_linker::<T, HasPortal>(l, T::portal)?;
    portal::callback::add_to_linker::<T, HasPortal>(l, T::portal)?;
    Ok(())
}

pub struct HasPortal;
impl HasData for HasPortal {
    type Data<'a> = Portal<'a>;
}

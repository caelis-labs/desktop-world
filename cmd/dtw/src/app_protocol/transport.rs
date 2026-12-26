//! Standard stdio CLI, lazy native factory and process lifecycle.
use super::{
    mcp,
    server::{Application, Factory, Server},
    wire::{self, WireError},
};
#[cfg(target_os = "linux")]
use crate::backends::linux::NativeBackend;
#[cfg(target_os = "macos")]
use crate::backends::macos::NativeBackend;
#[cfg(target_os = "windows")]
use crate::backends::windows::NativeBackend;
use crate::computer::{Backend, Error};
use serde_json::{json, Value};
use std::{
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
#[derive(Default)]
struct NativeFactory {
    catalog: Mutex<Option<Arc<NativeBackend>>>,
    #[cfg(target_os = "macos")]
    passive_reads: bool,
    #[cfg(target_os = "macos")]
    cursor: Arc<crate::backends::macos::CursorSession>,
    #[cfg(target_os = "windows")]
    cursor: Arc<crate::backends::windows::CursorSession>,
}
impl NativeFactory {
    fn for_connection(_impact: super::Impact) -> Self {
        #[cfg(target_os = "macos")]
        {
            Self {
                passive_reads: _impact != super::Impact::Standard,
                ..Self::default()
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::default()
        }
    }

    fn reader(&self) -> Result<Arc<NativeBackend>, Error> {
        retire_unavailable_catalog(&self.catalog)?;
        let mut slot = self.catalog.lock().unwrap();
        if slot.is_none() {
            #[cfg(target_os = "macos")]
            let reader = NativeBackend::spawn_for_session(Default::default(), self.passive_reads)?;
            #[cfg(not(target_os = "macos"))]
            let reader = NativeBackend::spawn()?;
            *slot = Some(Arc::new(reader));
        }
        Ok(slot.as_ref().unwrap().clone())
    }
}
fn retire_unavailable_catalog<B: Backend>(catalog: &Mutex<Option<Arc<B>>>) -> Result<(), Error> {
    let stopped = catalog
        .lock()
        .unwrap()
        .as_ref()
        .filter(|reader| !reader.is_available())
        .cloned();
    if let Some(reader) = stopped {
        let stopped = reader.shutdown();
        if stopped.is_err() && !reader.is_reaped() {
            stopped?;
        }
        let mut slot = catalog.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &reader))
        {
            *slot = None;
        }
    }
    Ok(())
}
impl Factory for NativeFactory {
    type Provider = NativeBackend;
    fn description(&self) -> Value {
        NativeBackend::description()
    }
    fn permissions(&self) -> Option<Value> {
        #[cfg(target_os = "macos")]
        {
            self.catalog
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|reader| reader.permissions())
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }
    fn catalog(&self) -> Result<Vec<Application>, Error> {
        // A previous read may have timed out and permanently stopped this
        // metadata worker. Recover only for this new request, after settling
        // the exact old owner; never retry the failed catalog call in place.
        let reader = self.reader()?;
        reader.catalog(Duration::from_secs(8)).map(|apps| {
            apps.into_iter()
                .map(|a| Application {
                    app_id: a.app_id,
                    app: a.app,
                    name: a.name,
                })
                .collect()
        })
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn discover(&self) -> Result<Value, Error> {
        self.reader()?.discover(Duration::from_secs(12))
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn resolve(&self, app_id: &str) -> Result<crate::computer::ApplicationTarget, Error> {
        self.reader()?
            .resolve_target(app_id, Duration::from_secs(8))
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn resolve_scope(
        &self,
        app_id: &str,
        left: Duration,
    ) -> Result<crate::computer::ApplicationTarget, Error> {
        self.reader()?
            .resolve_target(app_id, left.min(Duration::from_secs(8)))
    }
    fn connect(&self) -> Result<NativeBackend, Error> {
        #[cfg(target_os = "macos")]
        {
            NativeBackend::spawn_for_session(self.cursor.clone(), self.passive_reads)
        }
        #[cfg(target_os = "windows")]
        {
            NativeBackend::spawn_with_cursor(self.cursor.clone())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            NativeBackend::spawn()
        }
    }
    fn close_session(&self) -> Result<(), Error> {
        #[cfg(target_os = "macos")]
        self.cursor.close().map_err(|error| {
            Error::BackendFailed(format!("cursor presentation cleanup: {error}"))
        })?;
        #[cfg(target_os = "windows")]
        self.cursor.close().map_err(|error| {
            Error::BackendFailed(format!("Windows cursor presentation cleanup: {error}"))
        })?;
        Ok(())
    }
    fn close_catalog(&self) -> Result<(), Error> {
        let reader = self.catalog.lock().unwrap().clone();
        if let Some(reader) = reader {
            let stopped = reader.shutdown();
            if stopped.is_err() && !reader.is_reaped() {
                return stopped;
            }
            let mut slot = self.catalog.lock().unwrap();
            if slot
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &reader))
            {
                *slot = None;
            }
            return stopped;
        }
        Ok(())
    }
}
fn error(code: &str, message: &str) -> WireError {
    WireError {
        code: code.into(),
        message: message.into(),
        details: None,
    }
}
pub fn run(args: &[String]) -> Result<(), WireError> {
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["catalog"] => {
            let factory = NativeFactory::default();
            let apps = factory.catalog();
            factory.close_catalog().map_err(|e| wire::core_error(&e))?;
            println!(
                "{}",
                json!({"version":1,"apps":super::server::public_apps(apps.map_err(|e|wire::core_error(&e))?)})
            );
            Ok(())
        }
        ["mcp"] => serve(Server::new(NativeFactory::default())),
        ["mcp", flags @ ..] => {
            let impact = super::Impact::parse(flags)?;
            serve(Server::limited(
                NativeFactory::for_connection(impact),
                impact,
            ))
        }
        _ => Err(error(
            "invalid_arguments",
            "Usage: dtw mcp [--observe-only] [--no-foreground] | dtw app catalog",
        )),
    }
}

struct Watchdog(Arc<AtomicBool>);
impl Drop for Watchdog {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
fn serve(server: Arc<Server<NativeFactory>>) -> Result<(), WireError> {
    #[cfg(unix)]
    let parent_alive: Box<dyn Fn() -> bool + Send> = {
        let parent = unsafe { libc::getppid() };
        if parent <= 1 {
            return Err(error("parent_lost", "MCP client parent is unavailable"));
        }
        Box::new(move || unsafe { libc::getppid() } == parent)
    };
    #[cfg(target_os = "windows")]
    let parent_alive = crate::backends::windows::parent_alive_check()
        .map_err(|_| error("parent_lost", "Cannot retain MCP client parent identity"))?;
    let done = Arc::new(AtomicBool::new(false));
    let _watchdog = Watchdog(done.clone());
    let watched = Arc::downgrade(&server);
    std::thread::Builder::new()
        .name("dtw-client-parent".into())
        .spawn(move || {
            while !done.load(Ordering::Acquire) {
                if !parent_alive() {
                    let status = watched.upgrade().map_or(0, |s| cleanup_for_exit(&s));
                    std::process::exit(status);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
        .map_err(|_| error("transport_error", "Cannot start lifecycle watcher"))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|_| error("transport_error", "Cannot start MCP runtime"))?;
    let outcome = runtime.block_on(async {
        let (read, write) = rmcp::transport::stdio();
        mcp::serve_io(server, read, write).await
    });
    // Tokio's macOS stdio reader is a blocking task that cannot be aborted.
    // Native cleanup has completed; an open stdin must not prevent exit after
    // a write failure. Process exit will end the remaining stdio task.
    runtime.shutdown_timeout(Duration::from_millis(200));
    outcome
}

/// Background I/O failure must also stop a reader blocked on an open stdin.
/// Panics in cleanup are an unknown outcome; process exit still triggers each
/// owned native worker's parent-loss cleanup instead of leaving input alive.
fn report_error(failure: WireError) {
    // A client may close stderr along with stdout. Diagnostics cannot prevent cleanup.
    let _ = writeln!(io::stderr().lock(), "{}", super::Reply::error(failure).data);
}
fn cleanup_for_exit(server: &Server<NativeFactory>) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| server.close())) {
        Ok(Ok(())) => 0,
        Ok(Err(failure)) => {
            report_error(failure);
            2
        }
        Err(_) => {
            report_error(error(
                "shutdown_failed",
                "Cleanup panicked; native outcome remains unknown",
            ));
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::{
        ActionOutcome, BackendObservation, CallContext, Capability, ElementId, ProviderStamp,
        WindowTarget,
    };
    use std::sync::atomic::AtomicUsize;

    struct CatalogReader {
        available: AtomicBool,
        cleanup_fails: bool,
        reaped: bool,
        shutdowns: AtomicUsize,
    }
    impl Backend for CatalogReader {
        type Binding = ();
        fn is_available(&self) -> bool {
            self.available.load(Ordering::SeqCst)
        }
        fn is_reaped(&self) -> bool {
            self.reaped
        }
        fn stamp(&self) -> ProviderStamp {
            ProviderStamp {
                id: "catalog-test".into(),
                generation: 1,
            }
        }
        fn supports(&self, _: Capability) -> bool {
            false
        }
        fn shutdown(&self) -> Result<(), Error> {
            self.shutdowns.fetch_add(1, Ordering::SeqCst);
            if self.cleanup_fails {
                Err(Error::BackendFailed("original cleanup failure".into()))
            } else {
                Ok(())
            }
        }
        fn observe(
            &self,
            _: &WindowTarget,
            _: &CallContext<'_>,
        ) -> Result<BackendObservation<()>, Error> {
            panic!("catalog recovery must not invoke an operation")
        }
        fn press(
            &self,
            _: &WindowTarget,
            _: &(),
            _: ElementId,
            _: &CallContext<'_>,
        ) -> ActionOutcome {
            panic!("catalog recovery must not dispatch input")
        }
    }

    #[test]
    fn catalog_replacement_requires_cleanup_or_a_reaped_read_only_owner() {
        for (cleanup_fails, reaped) in [(false, false), (true, false), (true, true)] {
            let reader = Arc::new(CatalogReader {
                available: AtomicBool::new(true),
                cleanup_fails,
                reaped,
                shutdowns: AtomicUsize::new(0),
            });
            let catalog = Mutex::new(Some(reader.clone()));
            retire_unavailable_catalog(&catalog).unwrap();
            assert_eq!(reader.shutdowns.load(Ordering::SeqCst), 0);
            assert!(Arc::ptr_eq(
                catalog.lock().unwrap().as_ref().unwrap(),
                &reader
            ));
            reader.available.store(false, Ordering::SeqCst);
            let result = retire_unavailable_catalog(&catalog);
            assert_eq!(reader.shutdowns.load(Ordering::SeqCst), 1);
            if cleanup_fails && !reaped {
                assert_eq!(
                    result.unwrap_err(),
                    Error::BackendFailed("original cleanup failure".into())
                );
                assert!(Arc::ptr_eq(
                    catalog.lock().unwrap().as_ref().unwrap(),
                    &reader
                ));
            } else {
                result.unwrap();
                assert!(catalog.lock().unwrap().is_none());
            }
        }
    }

    #[test]
    fn removed_input_modes_are_rejected_before_starting_the_service() {
        for mode in ["auto", "background-only"] {
            let args = ["mcp", "--input-policy", mode].map(str::to_owned);
            assert_eq!(run(&args).unwrap_err().code, "invalid_arguments");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn both_limited_connections_require_passive_macos_reads() {
        use super::super::Impact;
        assert!(!NativeFactory::default().passive_reads);
        assert!(!NativeFactory::for_connection(Impact::Standard).passive_reads);
        for flags in [
            &["--observe-only"][..],
            &["--no-foreground"][..],
            &["--observe-only", "--no-foreground"][..],
        ] {
            let factory = NativeFactory::for_connection(Impact::parse(flags).unwrap());
            assert!(factory.passive_reads);
            assert!(factory.catalog.lock().unwrap().is_none());
        }
    }
}

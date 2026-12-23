//! LocalEngines with a fake runtime.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use dito_core::audio::AudioClip;
use dito_core::config::{ConfigStore, LocalTextParams};
use dito_core::error::ErrorKind;
use dito_core::factory::LocalBackend;
use dito_core::health::EngineStatus;
use dito_core::intent::{Intent, Reading, Request};
use dito_core::provider::{AsrRequest, ChatCancel, ChatMessage, ChatRequest, ChatRole, Example, TextRequest};
use dito_local::catalog::{FileSpec, ModelFormat, ModelKind, ModelSpec, Sampling};
use dito_local::managed_process::ManagedProcess;
use dito_local::{
    AsrOutput, AsrRuntime, EngineUsage, LlmRuntime, LocalEngines, ModelManager, NoRuntime, RuntimeError, RuntimeLoader,
};

const RECOMMENDED: Sampling = Sampling { temperature: 0.2, top_p: Some(0.9), top_k: None, max_tokens: None };

const NO_PARAMS: LocalTextParams = LocalTextParams { temperature: None, top_p: None, top_k: None, max_tokens: None };

struct Fake {
    loads: AtomicUsize,
    fail: bool,
}

struct FakeAsr;
impl AsrRuntime for FakeAsr {
    fn transcribe(
        &self,
        samples: &[f32],
        _: Option<&str>,
        _: &[String],
        _: &AtomicBool,
    ) -> Result<AsrOutput, RuntimeError> {
        Ok(AsrOutput { text: format!("{} samples", samples.len()), language: Some("ja".into()) })
    }
}
struct FakeLlm;
impl LlmRuntime for FakeLlm {
    fn generate(
        &self,
        _: &str,
        _: &[Example],
        user: &str,
        _: &Sampling,
        _: &AtomicBool,
    ) -> Result<String, RuntimeError> {
        Ok(user.to_uppercase())
    }
}

impl RuntimeLoader for Fake {
    fn load_asr(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        if self.fail { Err(RuntimeError::engine("out of memory")) } else { Ok(Arc::new(FakeAsr)) }
    }
    fn load_llm(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn LlmRuntime>, RuntimeError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(FakeLlm))
    }
}

fn installed_manager() -> (ModelManager, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Arc::new(ConfigStore::open(dir.path().join("c.toml")).unwrap());
    cfg.update(|c| c.models_dir = Some(dir.path().join("models"))).unwrap();
    let mk = |id: &str, kind| ModelSpec {
        id: id.into(),
        name: id.into(),
        kind,
        text_capabilities: (kind == ModelKind::Text).then_some(dito_local::catalog::QWEN35_TEXT_CAPABILITIES),
        files: vec![FileSpec { name: "f".into(), url: String::new(), size: 3, sha256: None }],
        parameters_m: 1,
        quantization: dito_local::catalog::Quantization::Q8_0,
        memory_mb: 1,
        format: match kind {
            ModelKind::Asr => ModelFormat::SenseVoice { model: "f", tokens: "f" },
            ModelKind::Text => ModelFormat::Chat { model: "f", disable_thinking: false, sampling: RECOMMENDED },
            ModelKind::Vad => ModelFormat::SileroVad { model: "f" },
        },
        language_focus: None,
        provenance: dito_local::catalog::ModelProvenance {
            publisher: "test",
            license: "MIT",
            source_url: "https://example.com/model",
            license_url: "https://example.com/license",
            notice: None,
        },
    };
    let mgr = ModelManager::with_catalog(
        vec![mk("asr", ModelKind::Asr), mk("llm", ModelKind::Text), mk("missing", ModelKind::Asr)],
        cfg,
    );
    for id in ["asr", "llm"] {
        std::fs::create_dir_all(mgr.model_dir(id)).unwrap();
        std::fs::write(mgr.model_dir(id).join("f"), b"abc").unwrap();
    }
    mgr.refresh();
    (mgr, dir)
}

#[tokio::test]
async fn warming_after_download_starts_both_models_and_reuses_loaded_runtimes() {
    let (mgr, _dir) = installed_manager();
    for id in ["asr", "llm"] {
        std::fs::remove_file(mgr.model_dir(id).join("f")).unwrap();
    }
    mgr.refresh();
    let fake = Arc::new(Fake { loads: AtomicUsize::new(0), fail: false });
    let engines = LocalEngines::new(mgr.clone(), fake.clone());
    for id in ["asr", "llm"] {
        engines.warm(id).await;
        assert_eq!(engines.status(id), EngineStatus::NotInstalled);
        std::fs::write(mgr.model_dir(id).join("f"), b"abc").unwrap();
    }
    assert_eq!(fake.loads.load(Ordering::SeqCst), 0);
    mgr.refresh();
    for _ in 0..2 {
        for id in ["asr", "llm"] {
            engines.warm(id).await;
            assert_eq!(engines.status(id), EngineStatus::Running);
        }
    }
    assert_eq!(fake.loads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn loads_lazily_once_and_runs_inference_off_the_async_thread() {
    let (mgr, _d) = installed_manager();
    let fake = Arc::new(Fake { loads: AtomicUsize::new(0), fail: false });
    let eng = LocalEngines::new(mgr, fake.clone());
    assert_eq!(eng.status("asr"), EngineStatus::Stopped);

    let clip = AudioClip::new(vec![0.1; 1600]);
    for _ in 0..2 {
        let t = eng.transcriber("asr").await.unwrap();
        let out = t.transcribe(&AsrRequest { clip: &clip, language: None, hotwords: &[] }).await.unwrap();
        assert_eq!(out.text, "1600 samples");
        assert_eq!(out.language.as_deref(), Some("ja"));
    }
    assert_eq!(fake.loads.load(Ordering::SeqCst), 1, "second call reuses the loaded runtime");
    assert_eq!(eng.status("asr"), EngineStatus::Running);

    let p = eng.text_model("llm", &NO_PARAMS).await.unwrap();
    assert_eq!(p.polish(&TextRequest { system: "s", examples: &[], text: "hi" }).await.unwrap(), "HI");
}

struct Reader;
impl LlmRuntime for Reader {
    fn generate(&self, _: &str, _: &[Example], _: &str, _: &Sampling, _: &AtomicBool) -> Result<String, RuntimeError> {
        Err(RuntimeError::engine("a router never generates"))
    }
    fn read(&self, request: &Request, _: &AtomicBool) -> Result<Reading, RuntimeError> {
        assert!(request.user.contains("translate it"), "the instruction reaches the model");
        Ok(Reading { option_logits: vec![0., 0., 8., 0., 0., 0., 0., 0.], features: Vec::new() })
    }
}

struct ReaderLoader;
impl RuntimeLoader for ReaderLoader {
    fn load_asr(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
        Err(RuntimeError::engine("no speech here"))
    }
    fn load_llm(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn LlmRuntime>, RuntimeError> {
        Ok(Arc::new(Reader))
    }
}

#[tokio::test]
async fn the_router_decides_on_the_loaded_chat_model_and_fails_without_one() {
    let (mgr, _d) = installed_manager();
    let eng = LocalEngines::new(mgr, Arc::new(ReaderLoader));
    let decision = eng.router("llm").await.unwrap().decide("translate it").await.unwrap();
    assert_eq!(decision.intent, Intent::Translate);
    assert!(decision.is_confident());
    assert_eq!(eng.router("asr").await.err().unwrap().kind, ErrorKind::Unavailable);
}

struct Probe(Arc<std::sync::Mutex<Option<Sampling>>>);
impl LlmRuntime for Probe {
    fn generate(
        &self,
        _: &str,
        _: &[Example],
        user: &str,
        sampling: &Sampling,
        _: &AtomicBool,
    ) -> Result<String, RuntimeError> {
        *self.0.lock().unwrap() = Some(*sampling);
        Ok(user.into())
    }
}
struct ProbeLoader(Arc<std::sync::Mutex<Option<Sampling>>>);
impl RuntimeLoader for ProbeLoader {
    fn load_asr(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
        Err(RuntimeError::engine("speech is not under test"))
    }
    fn load_llm(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn LlmRuntime>, RuntimeError> {
        Ok(Arc::new(Probe(self.0.clone())))
    }
}

#[tokio::test]
async fn a_text_model_samples_with_the_recommendation_under_the_parameters_of_its_model() {
    let (manager, _dir) = installed_manager();
    let seen = Arc::new(std::sync::Mutex::new(None));
    let engine = LocalEngines::new(manager, Arc::new(ProbeLoader(seen.clone())));
    let request = TextRequest { system: "s", examples: &[], text: "hi" };

    engine.text_model("llm", &NO_PARAMS).await.unwrap().polish(&request).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), Some(RECOMMENDED), "nothing set: the catalog's recommendation");

    let params = LocalTextParams { temperature: Some(0.7), top_k: Some(40), max_tokens: Some(64), ..NO_PARAMS };
    engine.text_model("llm", &params).await.unwrap().polish(&request).await.unwrap();
    let expected = Sampling { temperature: 0.7, top_p: Some(0.9), top_k: Some(40), max_tokens: Some(64) };
    assert_eq!(*seen.lock().unwrap(), Some(expected), "what is set wins, what is not keeps its recommendation");

    engine.text_model("llm", &NO_PARAMS).await.unwrap().polish(&request).await.unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        Some(RECOMMENDED),
        "parameters belong to one text_model, not to the loaded model"
    );
}

#[tokio::test]
async fn restart_reloads_the_runtime() {
    let (mgr, _d) = installed_manager();
    let fake = Arc::new(Fake { loads: AtomicUsize::new(0), fail: false });
    let eng = LocalEngines::new(mgr, fake.clone());
    eng.transcriber("asr").await.unwrap();
    assert_eq!(eng.restart("asr").await, EngineStatus::Running);
    assert_eq!(fake.loads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn not_installed_and_load_failures_are_reported_with_reasons() {
    let (mgr, _d) = installed_manager();
    let eng = LocalEngines::new(mgr, Arc::new(Fake { loads: AtomicUsize::new(0), fail: true }));
    assert_eq!(eng.status("missing"), EngineStatus::NotInstalled);
    assert_eq!(eng.transcriber("missing").await.err().unwrap().kind, ErrorKind::Unavailable);
    let err = eng.transcriber("asr").await.err().unwrap();
    assert_eq!(err.kind, ErrorKind::Unavailable);
    assert_eq!(eng.status("asr"), EngineStatus::Failed("out of memory".into()));
}

#[tokio::test]
async fn without_a_runtime_the_status_is_failed_never_a_fake_success() {
    let (mgr, _d) = installed_manager();
    let eng = LocalEngines::new(mgr, Arc::new(NoRuntime));
    assert!(eng.transcriber("asr").await.is_err());
    assert!(matches!(eng.status("asr"), EngineStatus::Failed(m) if m.contains("no inference runtime")));
}

#[derive(Clone)]
struct ControlledLoader {
    entered: std::sync::mpsc::Sender<()>,
    release: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
    block_drop: bool,
}
struct ControlledAsr {
    gate: Arc<ControlledLoader>,
}
impl AsrRuntime for ControlledAsr {
    fn transcribe(&self, _: &[f32], _: Option<&str>, _: &[String], _: &AtomicBool) -> Result<AsrOutput, RuntimeError> {
        Ok(AsrOutput { text: "test".into(), language: None })
    }
}
impl Drop for ControlledAsr {
    fn drop(&mut self) {
        self.gate.entered.send(()).unwrap();
        self.gate.release.lock().unwrap().recv().unwrap();
    }
}
impl RuntimeLoader for ControlledLoader {
    fn load_asr(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
        if self.block_drop {
            Ok(Arc::new(ControlledAsr { gate: Arc::new(self.clone()) }))
        } else {
            self.entered.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            Ok(Arc::new(FakeAsr))
        }
    }
    fn load_llm(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn LlmRuntime>, RuntimeError> {
        Ok(Arc::new(FakeLlm))
    }
}
fn controlled_engine(
    block_drop: bool,
) -> (Arc<LocalEngines>, tempfile::TempDir, std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (manager, dir) = installed_manager();
    let (entered, observe) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let loader = Arc::new(ControlledLoader { entered, release: Arc::new(std::sync::Mutex::new(gate)), block_drop });
    (LocalEngines::new(manager, loader), dir, observe, release)
}

#[tokio::test]
async fn runtime_release_is_observable_as_stopping_without_holding_the_status_lock() {
    let (engine, _dir, entered, release) = controlled_engine(true);
    engine.warm("asr").await;
    let retiring = engine.clone();
    let task = tokio::task::spawn_blocking(move || retiring.unload("asr"));
    entered.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert_eq!(engine.status("asr"), EngineStatus::Stopping);
    release.send(()).unwrap();
    task.await.unwrap();
    assert_eq!(engine.status("asr"), EngineStatus::Stopped);
}

#[tokio::test]
async fn deleting_a_running_model_unloads_it_before_its_files_go_and_a_new_download_is_loaded_afresh() {
    let (engine, _dir, entered, release) = controlled_engine(true);
    engine.warm("asr").await;
    let file = engine.manager().model_dir("asr").join("f");
    let deleting = engine.clone();
    let task = tokio::task::spawn_blocking(move || deleting.delete("asr"));
    entered.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(file.exists(), "the runtime is still going away");
    release.send(()).unwrap();
    task.await.unwrap().unwrap();
    assert!(!file.exists());
    assert_eq!(engine.status("asr"), EngineStatus::NotInstalled);

    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"abc").unwrap();
    engine.manager().refresh();
    assert_eq!(engine.status("asr"), EngineStatus::Stopped, "the old copy does not run on");
}

#[tokio::test]
async fn deleting_waits_for_a_load_or_a_stop_that_is_still_running() {
    for stopping in [false, true] {
        let (engine, _dir, entered, release) = controlled_engine(stopping);
        let file = engine.manager().model_dir("asr").join("f");
        let running = engine.clone();
        let busy = if stopping {
            engine.warm("asr").await;
            tokio::task::spawn_blocking(move || running.unload("asr"))
        } else {
            let task = tokio::spawn(async move { running.warm("asr").await });
            tokio::task::yield_now().await;
            task
        };
        entered.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let deleting = engine.clone();
        let task = tokio::task::spawn_blocking(move || deleting.delete("asr"));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!task.is_finished() && file.exists(), "stopping: {stopping}");
        release.send(()).unwrap();
        busy.await.unwrap();
        task.await.unwrap().unwrap();
        assert!(!file.exists());
    }
}

#[tokio::test]
async fn stopping_during_load_does_not_publish_the_finished_runtime() {
    let (engine, _dir, entered, release) = controlled_engine(false);
    let loading = engine.clone();
    let task = tokio::spawn(async move { loading.warm("asr").await });
    // Let the async task reach its blocking loader before waiting on its signal.
    tokio::task::yield_now().await;
    entered.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    engine.unload("asr");
    assert_eq!(engine.status("asr"), EngineStatus::Stopping);
    release.send(()).unwrap();
    task.await.unwrap();
    assert_eq!(engine.status("asr"), EngineStatus::Stopped);
}

const WAIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn a_loaded_model_is_returned_while_another_model_is_still_loading() {
    let (engine, _dir, entered, release) = controlled_engine(false);
    engine.warm("llm").await;
    let loading = engine.clone();
    let task = tokio::spawn(async move { loading.warm("asr").await });
    tokio::task::yield_now().await;
    entered.recv_timeout(WAIT).unwrap();
    assert_eq!(engine.status("asr"), EngineStatus::Loading);
    tokio::time::timeout(WAIT, engine.text_model("llm", &NO_PARAMS))
        .await
        .expect("the loaded model waited for the other model's load")
        .unwrap();
    release.send(()).unwrap();
    task.await.unwrap();
    assert_eq!(engine.status("asr"), EngineStatus::Running);
}

#[tokio::test]
async fn a_model_a_request_still_waits_to_load_is_not_released_yet() {
    let (engine, _dir, entered, release) = controlled_engine(false);
    let loading = engine.clone();
    let first = tokio::spawn(async move { loading.warm("asr").await });
    tokio::task::yield_now().await;
    entered.recv_timeout(WAIT).unwrap();
    let waiting = engine.clone();
    let second = tokio::spawn(async move { waiting.warm("llm").await });
    tokio::task::yield_now().await;
    assert_eq!(engine.status("llm"), EngineStatus::Stopped, "it waits behind the other load");
    assert!(!engine.release("llm"));

    release.send(()).unwrap();
    first.await.unwrap();
    second.await.unwrap();
    assert_eq!(engine.status("llm"), EngineStatus::Running);
    assert!(engine.release("llm"));
    assert_eq!(engine.status("llm"), EngineStatus::Stopped);
}

struct CancellableLoader(std::sync::mpsc::Sender<()>);

impl RuntimeLoader for CancellableLoader {
    fn load_asr(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
        Err(RuntimeError::engine("cancellable loader required"))
    }

    fn load_llm(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn LlmRuntime>, RuntimeError> {
        Err(RuntimeError::engine("speech only"))
    }

    fn load_asr_cancellable(
        &self,
        _: &ModelSpec,
        _: &Path,
        stop: &AtomicBool,
    ) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
        self.0.send(()).unwrap();
        let deadline = std::time::Instant::now() + WAIT;
        while !stop.load(Ordering::Relaxed) {
            assert!(std::time::Instant::now() < deadline, "startup never received cancellation");
            std::thread::sleep(Duration::from_millis(1));
        }
        Err(RuntimeError::Cancelled)
    }
}

#[tokio::test]
async fn stop_interrupts_startup_instead_of_waiting_for_a_model_to_finish_loading() {
    let (manager, _dir) = installed_manager();
    let (entered, received) = std::sync::mpsc::channel();
    let engine = LocalEngines::new(manager, Arc::new(CancellableLoader(entered)));
    let loading = engine.clone();
    let task = tokio::spawn(async move { loading.warm("asr").await });
    tokio::task::yield_now().await;
    received.recv_timeout(WAIT).unwrap();
    engine.unload("asr");
    tokio::time::timeout(WAIT, task).await.unwrap().unwrap();
    assert_eq!(engine.status("asr"), EngineStatus::Stopped);
}

#[tokio::test]
async fn abandoning_startup_does_not_leave_the_model_stuck_loading() {
    let (manager, _dir) = installed_manager();
    let (entered, received) = std::sync::mpsc::channel();
    let engine = LocalEngines::new(manager, Arc::new(CancellableLoader(entered)));
    let loading = engine.clone();
    let task = tokio::spawn(async move { loading.warm("asr").await });
    tokio::task::yield_now().await;
    received.recv_timeout(WAIT).unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::timeout(WAIT, async {
        while engine.status("asr") != EngineStatus::Stopped {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}

struct ManagedFake(AtomicBool);

impl AsrRuntime for ManagedFake {
    fn shutdown(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn failure(&self) -> Option<String> {
        self.0.load(Ordering::Relaxed).then(|| "worker exited".into())
    }

    fn transcribe(&self, _: &[f32], _: Option<&str>, _: &[String], _: &AtomicBool) -> Result<AsrOutput, RuntimeError> {
        match AsrRuntime::failure(self) {
            Some(error) => Err(RuntimeError::engine(error)),
            None => Ok(AsrOutput { text: "speech".into(), language: None }),
        }
    }
}

impl LlmRuntime for ManagedFake {
    fn shutdown(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn failure(&self) -> Option<String> {
        self.0.load(Ordering::Relaxed).then(|| "worker exited".into())
    }

    fn generate(&self, _: &str, _: &[Example], _: &str, _: &Sampling, _: &AtomicBool) -> Result<String, RuntimeError> {
        match LlmRuntime::failure(self) {
            Some(error) => Err(RuntimeError::engine(error)),
            None => Ok("polished".into()),
        }
    }
}

struct ManagedLoader(Arc<ManagedFake>);

impl RuntimeLoader for ManagedLoader {
    fn load_asr(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
        Ok(self.0.clone())
    }

    fn load_llm(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn LlmRuntime>, RuntimeError> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn stop_releases_a_worker_while_a_transcriber_is_retained() {
    let (manager, _dir) = installed_manager();
    let runtime = Arc::new(ManagedFake(AtomicBool::new(false)));
    let engine = LocalEngines::new(manager, Arc::new(ManagedLoader(runtime.clone())));
    let retained = engine.transcriber("asr").await.unwrap();
    engine.unload("asr");
    assert!(runtime.0.load(Ordering::Relaxed));
    let clip = AudioClip::silence(0.1);
    assert!(retained.transcribe(&AsrRequest { clip: &clip, language: None, hotwords: &[] }).await.is_err());
    assert_eq!(engine.status("asr"), EngineStatus::Stopped);
}

#[tokio::test]
async fn a_worker_that_exits_is_failed_instead_of_still_running() {
    let (manager, _dir) = installed_manager();
    let runtime = Arc::new(ManagedFake(AtomicBool::new(false)));
    let engine = LocalEngines::new(manager, Arc::new(ManagedLoader(runtime.clone())));
    engine.warm("asr").await;
    runtime.0.store(true, Ordering::Relaxed);
    assert_eq!(engine.status("asr"), EngineStatus::Failed("worker exited".into()));
    // The next use replaces the worker. This loader hands back the same exited one, so no result comes from it.
    let transcriber = engine.transcriber("asr").await.unwrap();
    let clip = AudioClip::silence(0.1);
    assert!(transcriber.transcribe(&AsrRequest { clip: &clip, language: None, hotwords: &[] }).await.is_err());
}

#[tokio::test]
async fn stop_releases_a_llm_worker_while_a_text_model_is_retained() {
    let (manager, _dir) = installed_manager();
    let runtime = Arc::new(ManagedFake(AtomicBool::new(false)));
    let engine = LocalEngines::new(manager, Arc::new(ManagedLoader(runtime.clone())));
    let retained = engine.text_model("llm", &Default::default()).await.unwrap();
    engine.unload("llm");
    assert!(runtime.0.load(Ordering::Relaxed));
    let req = TextRequest { system: "sys", examples: &[], text: "hi" };
    assert!(retained.polish(&req).await.is_err());
    assert_eq!(engine.status("llm"), EngineStatus::Stopped);
}

#[tokio::test]
async fn a_llm_worker_that_exits_is_failed_instead_of_still_running() {
    let (manager, _dir) = installed_manager();
    let runtime = Arc::new(ManagedFake(AtomicBool::new(false)));
    let engine = LocalEngines::new(manager, Arc::new(ManagedLoader(runtime.clone())));
    engine.warm("llm").await;
    runtime.0.store(true, Ordering::Relaxed);
    assert_eq!(engine.status("llm"), EngineStatus::Failed("worker exited".into()));
    let model = engine.text_model("llm", &Default::default()).await.unwrap();
    assert!(model.polish(&TextRequest { system: "sys", examples: &[], text: "hi" }).await.is_err());
}

/// One runtime serving as both the speech and the language model, so a test decides how every inference call ends.
struct Shared<R>(Arc<R>);
impl<R: AsrRuntime + LlmRuntime + 'static> RuntimeLoader for Shared<R> {
    fn load_asr(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
        Ok(self.0.clone())
    }
    fn load_llm(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn LlmRuntime>, RuntimeError> {
        Ok(self.0.clone())
    }
}
fn engine_with<R: AsrRuntime + LlmRuntime + 'static>(runtime: R) -> (Arc<LocalEngines>, tempfile::TempDir) {
    let (manager, dir) = installed_manager();
    (LocalEngines::new(manager, Arc::new(Shared(Arc::new(runtime)))), dir)
}

/// Keeps decoding until the stop flag is raised, like a model still generating when its dictation is cancelled.
struct Spinning(std::sync::mpsc::Sender<&'static str>);
impl Spinning {
    fn spin(&self, stop: &AtomicBool) -> RuntimeError {
        let _ = self.0.send("started");
        // Bounded, so a flag that never arrives fails the test instead of hanging the Tokio runtime's shutdown.
        for _ in 0..10_000 {
            if stop.load(Ordering::Relaxed) {
                let _ = self.0.send("saw stop");
                return RuntimeError::Cancelled;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        RuntimeError::engine("the stop flag was never raised")
    }
}
impl AsrRuntime for Spinning {
    fn transcribe(
        &self,
        _: &[f32],
        _: Option<&str>,
        _: &[String],
        stop: &AtomicBool,
    ) -> Result<AsrOutput, RuntimeError> {
        Err(self.spin(stop))
    }
}
impl LlmRuntime for Spinning {
    fn generate(
        &self,
        _: &str,
        _: &[Example],
        _: &str,
        _: &Sampling,
        stop: &AtomicBool,
    ) -> Result<String, RuntimeError> {
        Err(self.spin(stop))
    }
}

async fn abort_and_expect_stop<T>(call: tokio::task::JoinHandle<T>, events: &std::sync::mpsc::Receiver<&'static str>) {
    // Let the task reach its blocking call before waiting on the runtime's signal.
    tokio::task::yield_now().await;
    assert_eq!(events.recv_timeout(WAIT), Ok("started"));
    call.abort();
    assert!(call.await.is_err_and(|e| e.is_cancelled()), "the call finished instead of being dropped");
    assert_eq!(events.recv_timeout(WAIT), Ok("saw stop"), "the runtime kept generating for a dropped call");
}

#[tokio::test]
async fn dropping_a_polish_call_raises_the_stop_flag_for_the_runtime() {
    let (events, observed) = std::sync::mpsc::channel();
    let (engine, _dir) = engine_with(Spinning(events));
    let text_model = engine.text_model("llm", &NO_PARAMS).await.unwrap();
    let call =
        tokio::spawn(async move { text_model.polish(&TextRequest { system: "s", examples: &[], text: "hi" }).await });
    abort_and_expect_stop(call, &observed).await;
}

#[tokio::test]
async fn dropping_a_transcription_call_raises_the_stop_flag_for_the_runtime() {
    let (events, observed) = std::sync::mpsc::channel();
    let (engine, _dir) = engine_with(Spinning(events));
    let transcriber = engine.transcriber("asr").await.unwrap();
    let call = tokio::spawn(async move {
        let clip = AudioClip::new(vec![0.1; 1600]);
        transcriber.transcribe(&AsrRequest { clip: &clip, language: None, hotwords: &[] }).await
    });
    abort_and_expect_stop(call, &observed).await;
}

struct CutOff;
impl AsrRuntime for CutOff {
    fn transcribe(&self, _: &[f32], _: Option<&str>, _: &[String], _: &AtomicBool) -> Result<AsrOutput, RuntimeError> {
        Err(RuntimeError::Truncated)
    }
}
impl LlmRuntime for CutOff {
    fn generate(&self, _: &str, _: &[Example], _: &str, _: &Sampling, _: &AtomicBool) -> Result<String, RuntimeError> {
        Err(RuntimeError::Truncated)
    }
}

#[tokio::test]
async fn output_cut_off_at_the_token_limit_is_a_bad_response_not_a_result() {
    let (engine, _dir) = engine_with(CutOff);
    let text_model = engine.text_model("llm", &NO_PARAMS).await.unwrap();
    let polished = text_model.polish(&TextRequest { system: "s", examples: &[], text: "hi" }).await;
    assert_eq!(polished.err().unwrap().kind, ErrorKind::BadResponse);

    let clip = AudioClip::new(vec![0.1; 1600]);
    let transcriber = engine.transcriber("asr").await.unwrap();
    let heard = transcriber.transcribe(&AsrRequest { clip: &clip, language: None, hotwords: &[] }).await;
    assert_eq!(heard.err().unwrap().kind, ErrorKind::BadResponse);
}

/// Emits a piece every few milliseconds until it is stopped, and reports the sampling it was given.
struct Streaming(Arc<std::sync::Mutex<Option<Sampling>>>);
impl AsrRuntime for Streaming {
    fn transcribe(&self, _: &[f32], _: Option<&str>, _: &[String], _: &AtomicBool) -> Result<AsrOutput, RuntimeError> {
        unreachable!("a text model test")
    }
}
impl LlmRuntime for Streaming {
    fn generate(&self, _: &str, _: &[Example], _: &str, _: &Sampling, _: &AtomicBool) -> Result<String, RuntimeError> {
        unreachable!("chat does not go through generate")
    }

    fn chat(
        &self,
        _: &[dito_core::provider::ChatMessage],
        sampling: &Sampling,
        _: Option<bool>,
        on_piece: &mut dyn FnMut(&str),
        stop: &AtomicBool,
    ) -> Result<String, RuntimeError> {
        *self.0.lock().unwrap() = Some(*sampling);
        let mut reply = String::new();
        for i in 0..400 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let piece = format!("{} ", i % 10);
            on_piece(&piece);
            reply.push_str(&piece);
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(reply)
    }
}

#[tokio::test]
async fn a_local_chat_streams_its_pieces_with_the_request_sampling_and_stops_on_cancel() {
    let seen = Arc::new(std::sync::Mutex::new(None));
    let (engine, _dir) = engine_with(Streaming(seen.clone()));
    let params = LocalTextParams { top_p: Some(0.5), ..NO_PARAMS };
    let text_model = engine.text_model("llm", &params).await.unwrap();
    let request = ChatRequest {
        messages: vec![ChatMessage::new(ChatRole::User, "hi")],
        temperature: Some(0.9),
        max_tokens: Some(7),
        ..ChatRequest::default()
    };

    let cancel = ChatCancel::default();
    let mut pieces: Vec<String> = Vec::new();
    let reply = text_model
        .chat(
            &request,
            &mut |piece| {
                pieces.push(piece.to_string());
                if pieces.len() == 3 {
                    cancel.cancel();
                }
            },
            &cancel,
        )
        .await
        .unwrap();
    assert!(pieces.len() >= 3 && pieces.len() < 100, "{} pieces", pieces.len());
    assert_eq!(reply, pieces.concat(), "the reply is what was streamed");
    let sampling = seen.lock().unwrap().expect("the runtime was called");
    assert_eq!(
        (sampling.temperature, sampling.top_p, sampling.max_tokens),
        (0.9, Some(0.5), Some(7)),
        "the request replaces the configuration field by field and the rest is kept"
    );
}

/// A runtime whose worker is a real process, so the engine observes a genuine exit.
struct ProcessRuntime(ManagedProcess);

impl AsrRuntime for ProcessRuntime {
    fn shutdown(&self) {
        self.0.shutdown();
    }

    fn failure(&self) -> Option<String> {
        self.0.failure()
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.0.pid())
    }

    fn transcribe(&self, _: &[f32], _: Option<&str>, _: &[String], _: &AtomicBool) -> Result<AsrOutput, RuntimeError> {
        match self.0.failure() {
            Some(error) => Err(RuntimeError::engine(error)),
            None => Ok(AsrOutput { text: "speech".into(), language: None }),
        }
    }
}

impl LlmRuntime for ProcessRuntime {
    fn shutdown(&self) {
        self.0.shutdown();
    }

    fn failure(&self) -> Option<String> {
        self.0.failure()
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.0.pid())
    }

    fn generate(&self, _: &str, _: &[Example], _: &str, _: &Sampling, _: &AtomicBool) -> Result<String, RuntimeError> {
        match self.0.failure() {
            Some(error) => Err(RuntimeError::engine(error)),
            None => Ok("polished".into()),
        }
    }
}

/// The first worker it hands out exits at once; every later one stays up.
struct ProcessLoader {
    loads: AtomicUsize,
    first: std::sync::Mutex<Option<Arc<ProcessRuntime>>>,
}

impl ProcessLoader {
    fn load(&self) -> Result<Arc<ProcessRuntime>, RuntimeError> {
        let mut first = self.first.lock().unwrap();
        let initial = first.is_none();
        let (program, args): (&str, &[&str]) = if initial { ("/usr/bin/false", &[]) } else { ("/bin/sleep", &["60"]) };
        let runtime = Arc::new(ProcessRuntime(ManagedProcess::spawn(
            Path::new(program),
            &args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<String>>(),
            tempfile::tempfile().unwrap(),
        )?));
        if initial {
            *first = Some(Arc::clone(&runtime));
        }
        self.loads.fetch_add(1, Ordering::SeqCst);
        Ok(runtime)
    }
}

impl RuntimeLoader for ProcessLoader {
    fn load_asr(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
        let runtime: Arc<dyn AsrRuntime> = self.load()?;
        Ok(runtime)
    }

    fn load_llm(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn LlmRuntime>, RuntimeError> {
        let runtime: Arc<dyn LlmRuntime> = self.load()?;
        Ok(runtime)
    }
}

struct DeadWorker {
    id: &'static str,
    engine: Arc<LocalEngines>,
    loader: Arc<ProcessLoader>,
    dead: Arc<ProcessRuntime>,
    _dir: tempfile::TempDir,
}

/// An engine whose worker for `id` has exited, and whose status reports it while nothing asks for the model.
async fn engine_with_dead_worker(id: &'static str) -> DeadWorker {
    let (manager, dir) = installed_manager();
    let loader = Arc::new(ProcessLoader { loads: AtomicUsize::new(0), first: std::sync::Mutex::new(None) });
    let engine = LocalEngines::new(manager, loader.clone());
    engine.warm(id).await;
    let dead = loader.first.lock().unwrap().clone().expect("the first worker was loaded");
    tokio::time::timeout(WAIT, async {
        while !matches!(engine.status(id), EngineStatus::Failed(reason) if reason.starts_with("model worker exited")) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the worker's exit was never reported");
    assert_eq!(loader.loads.load(Ordering::SeqCst), 1);
    DeadWorker { id, engine, loader, dead, _dir: dir }
}

fn assert_replaced(test: &DeadWorker) {
    assert_eq!(test.loader.loads.load(Ordering::SeqCst), 2, "the waiting caller loaded the fresh worker again");
    assert_eq!(test.engine.status(test.id), EngineStatus::Running);
    let failure = test.dead.0.failure();
    assert_eq!(failure.as_deref(), Some("model worker is stopped"), "the dead worker was not released");
    test.engine.unload_all();
}

#[tokio::test]
async fn a_dead_speech_worker_is_replaced_by_the_next_load() {
    let test = engine_with_dead_worker("asr").await;
    // The second caller waits for the first one's load and must find the fresh worker.
    let (first, second) = tokio::join!(test.engine.transcriber("asr"), test.engine.transcriber("asr"));
    let clip = AudioClip::silence(0.1);
    let request = AsrRequest { clip: &clip, language: None, hotwords: &[] };
    for transcriber in [first.unwrap(), second.unwrap()] {
        assert_eq!(transcriber.transcribe(&request).await.unwrap().text, "speech");
    }
    assert_replaced(&test);
}

#[tokio::test]
async fn a_dead_text_worker_is_replaced_by_the_next_load() {
    let test = engine_with_dead_worker("llm").await;
    let (first, second) =
        tokio::join!(test.engine.text_model("llm", &NO_PARAMS), test.engine.text_model("llm", &NO_PARAMS));
    let request = TextRequest { system: "s", examples: &[], text: "hi" };
    for model in [first.unwrap(), second.unwrap()] {
        assert_eq!(model.polish(&request).await.unwrap(), "polished");
    }
    assert_replaced(&test);
}

/// A worker that has exited. The PID it left behind is this test's own, as it would be once the system reuses it.
struct ExitedWorker;

impl AsrRuntime for ExitedWorker {
    fn failure(&self) -> Option<String> {
        Some("worker exited".into())
    }

    fn process_id(&self) -> Option<u32> {
        Some(std::process::id())
    }

    fn transcribe(&self, _: &[f32], _: Option<&str>, _: &[String], _: &AtomicBool) -> Result<AsrOutput, RuntimeError> {
        unreachable!("this worker has exited")
    }
}

impl LlmRuntime for ExitedWorker {
    fn failure(&self) -> Option<String> {
        Some("worker exited".into())
    }

    fn process_id(&self) -> Option<u32> {
        Some(std::process::id())
    }

    fn generate(&self, _: &str, _: &[Example], _: &str, _: &Sampling, _: &AtomicBool) -> Result<String, RuntimeError> {
        unreachable!("this worker has exited")
    }
}

#[tokio::test]
async fn the_usage_of_an_exited_worker_is_zero_whatever_its_pid_belongs_to_now() {
    let (engine, _dir) = engine_with(ExitedWorker);
    engine.warm("asr").await;
    assert_eq!(engine.status("asr"), EngineStatus::Failed("worker exited".into()));
    // The PID is live, so a read of it would answer with this process's figures.
    assert!(dito_local::process_usage_for(std::process::id()).memory_bytes > 0);
    assert_eq!(engine.usage("asr"), EngineUsage::default());
}

/// A worker that has exited, whose release waits for the test as a slow reap would.
struct SlowRelease {
    entered: std::sync::mpsc::Sender<()>,
    release: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl SlowRelease {
    fn wait_for_release(&self) {
        let _ = self.entered.send(());
        self.release.lock().unwrap().recv_timeout(WAIT).expect("the release was never allowed");
    }
}

impl AsrRuntime for SlowRelease {
    fn shutdown(&self) {
        self.wait_for_release();
    }

    fn failure(&self) -> Option<String> {
        Some("worker exited".into())
    }

    fn transcribe(&self, _: &[f32], _: Option<&str>, _: &[String], _: &AtomicBool) -> Result<AsrOutput, RuntimeError> {
        unreachable!("this worker has exited")
    }
}

impl LlmRuntime for SlowRelease {
    fn shutdown(&self) {
        self.wait_for_release();
    }

    fn failure(&self) -> Option<String> {
        Some("worker exited".into())
    }

    fn generate(&self, _: &str, _: &[Example], _: &str, _: &Sampling, _: &AtomicBool) -> Result<String, RuntimeError> {
        unreachable!("this worker has exited")
    }
}

/// Hands out an exited worker and counts every load it is asked for.
struct SlowReleaseLoader {
    runtime: Arc<SlowRelease>,
    loads: Arc<AtomicUsize>,
}

impl RuntimeLoader for SlowReleaseLoader {
    fn load_asr(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn AsrRuntime>, RuntimeError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        let runtime: Arc<dyn AsrRuntime> = self.runtime.clone();
        Ok(runtime)
    }

    fn load_llm(&self, _: &ModelSpec, _: &Path) -> Result<Arc<dyn LlmRuntime>, RuntimeError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        let runtime: Arc<dyn LlmRuntime> = self.runtime.clone();
        Ok(runtime)
    }
}

struct Releasing {
    engine: Arc<LocalEngines>,
    loads: Arc<AtomicUsize>,
    release: std::sync::mpsc::Sender<()>,
    _dir: tempfile::TempDir,
}

/// An engine whose replacement of an exited worker is under way, and is now releasing it.
async fn engine_releasing_its_dead_worker() -> (Releasing, tokio::task::JoinHandle<()>) {
    let (entered, observe) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let loads = Arc::new(AtomicUsize::new(0));
    let loader = Arc::new(SlowReleaseLoader {
        runtime: Arc::new(SlowRelease { entered, release: Arc::new(std::sync::Mutex::new(gate)) }),
        loads: loads.clone(),
    });
    let (manager, dir) = installed_manager();
    let engine = LocalEngines::new(manager, loader);
    engine.warm("asr").await;
    assert_eq!(engine.status("asr"), EngineStatus::Failed("worker exited".into()));
    let replacing = engine.clone();
    let task = tokio::spawn(async move { replacing.warm("asr").await });
    // Let the task reach the blocking release before waiting on its signal.
    tokio::task::yield_now().await;
    observe.recv_timeout(WAIT).unwrap();
    assert_eq!(engine.status("asr"), EngineStatus::Loading);
    (Releasing { engine, loads, release, _dir: dir }, task)
}

#[tokio::test]
async fn unloading_while_an_exited_worker_is_released_starts_no_replacement_load() {
    let (test, task) = engine_releasing_its_dead_worker().await;
    test.engine.unload("asr");
    test.release.send(()).unwrap();
    task.await.unwrap();
    assert_eq!(test.loads.load(Ordering::SeqCst), 1, "a replacement was loaded although the model was stopped");
    assert_eq!(test.engine.status("asr"), EngineStatus::Stopped);
}

#[tokio::test]
async fn dropping_the_load_while_an_exited_worker_is_released_leaves_no_model_loading() {
    let (test, task) = engine_releasing_its_dead_worker().await;
    task.abort();
    assert!(task.await.is_err_and(|error| error.is_cancelled()), "the load finished instead of being dropped");
    test.release.send(()).unwrap();
    tokio::time::timeout(WAIT, async {
        while test.engine.status("asr") != EngineStatus::Stopped {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the model stayed loading");
    assert_eq!(test.loads.load(Ordering::SeqCst), 1, "a replacement was loaded although the load was dropped");
}

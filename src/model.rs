use crate::repo::twin_home;
use crate::store::Vector;
use anyhow::{Context, Result, anyhow, bail, ensure};
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::{AutoDevicePolicy, SessionBuilder};
use ort::value::Tensor;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;
use tokenizers::{EncodeOptions, Tokenizer};

const REPO: &str = "onnx-community/embeddinggemma-2-ONNX";
const REVISION: &str = "daa72c51243991dfcaf9f9137d2c573d8f7790c0";
const FILES: [(&str, &str); 3] = [
    ("tokenizer.json", "4d777ef5bdc1aa36227abdfb77c3e49e7b9c892d16e1b6bda41c393504828be4"),
    ("onnx/model_q4.onnx", "f9eeba97acddf139b8ee2ddf04bc30dceafa88de93fadf74d7644e0d61a477a9"),
    ("onnx/model_q4.onnx_data", "c3975f2d1ab7a1878ae31a7d7a9b7804a827aff3800b60dfceafce21cac3df49"),
];
/// The model gives 768 numbers and is trained so that the first 256 work alone.
const DIMENSIONS: usize = 256;
/// A batch holds this many tokens, padding included: memory and time grow with it.
const BATCH_TOKENS: usize = 1024;
/// For one batch, or for opening the model and the first batch. Both normally take 1 or 2 seconds at most.
const GPU_LIMIT: Duration = Duration::from_secs(10);

/// Part of every stored key, so vectors of another model are never compared.
pub const MODEL_ID: &str = "embeddinggemma-2/q4/256/daa72c51";

pub trait Embedder {
    /// Unit vectors, in the order of `texts`.
    fn embed(&mut self, texts: &[String]) -> Result<Vec<Vector>>;
}

pub fn model_dir() -> PathBuf {
    std::env::var_os("TWIN_MODEL_DIR").map_or_else(|| twin_home().join("models").join(format!("embeddinggemma-2-{}", &REVISION[..8])), PathBuf::from)
}

pub fn is_installed(folder: &Path) -> bool {
    FILES.iter().all(|(file, _)| folder.join(file).is_file())
}

/// Downloads the pinned files that are missing. A file is put in place only once its hash matches.
pub fn install(folder: &Path) -> Result<()> {
    for (file, expected) in FILES {
        let target = folder.join(file);
        if target.is_file() {
            continue;
        }
        eprintln!("downloading {file}");
        std::fs::create_dir_all(target.parent().context("a model file has a folder")?)?;
        let part = target.with_extension(format!("{}.part", std::process::id()));
        let result = download(&format!("https://huggingface.co/{REPO}/resolve/{REVISION}/{file}"), &part, expected);
        if result.is_ok() {
            std::fs::rename(&part, &target)?;
        } else {
            let _ = std::fs::remove_file(&part);
        }
        result.with_context(|| format!("downloading {file}"))?;
    }
    Ok(())
}

fn download(url: &str, path: &Path, expected: &str) -> Result<()> {
    let mut body = ureq::get(url).call()?.into_body().into_reader();
    let mut file = File::create(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let read = body.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        file.write_all(&buffer[..read])?;
    }
    file.sync_all()?;
    let actual: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    ensure!(actual == expected, "the content is not the pinned version");
    Ok(())
}

/// Token ids, one row per text.
type Rows = Vec<Vec<i64>>;

pub struct Model {
    tokenizer: Tokenizer,
    /// None once the GPU has failed or stopped answering.
    gpu: Option<Gpu>,
    /// Loaded when first needed.
    cpu: Option<Session>,
    path: PathBuf,
}

impl Model {
    /// On the GPU of a Mac; on the CPU elsewhere, or with `TWIN_DEVICE=cpu`.
    pub fn load(folder: &Path) -> Result<Model> {
        Model::load_on(folder, cfg!(target_os = "macos") && std::env::var("TWIN_DEVICE").as_deref() != Ok("cpu"))
    }

    pub fn load_on(folder: &Path, gpu: bool) -> Result<Model> {
        let tokenizer = tokenizers::from_file(folder.join("tokenizer.json")).map_err(|error| anyhow!("{error}"))?;
        let path = folder.join("onnx/model_q4.onnx");
        let gpu = gpu.then(|| {
            let path = path.clone();
            Gpu::start(GPU_LIMIT, move || {
                let mut session = open_session(&path, true)?;
                Ok(move |rows: &Rows| run(&mut session, rows))
            })
        });
        Ok(Model { tokenizer, gpu, cpu: None, path })
    }

    fn tokens(&self, text: &str) -> Result<Vec<i64>> {
        let encoded = self.tokenizer.encode(text, &EncodeOptions::default()).wait().map_err(|error| anyhow!("{error}"))?;
        Ok(encoded[0].ids().iter().map(|&id| i64::from(id)).collect())
    }

    fn run(&mut self, rows: Rows) -> Result<Vec<Vector>> {
        if let Some(gpu) = &mut self.gpu {
            match gpu.run(rows.clone()) {
                Ok(vectors) => return Ok(vectors),
                Err(error) => eprintln!("twin: {error:#}; using the CPU, which is slower"),
            }
            self.gpu = None;
        }
        if self.cpu.is_none() {
            self.cpu = Some(open_session(&self.path, false)?);
        }
        run(self.cpu.as_mut().context("the CPU session was just opened")?, &rows)
    }
}

/// A Mac's GPU can stop answering without an error, for example when memory is short.
/// So it works on a thread of its own, which can be left behind.
struct Gpu {
    ask: Option<Sender<Rows>>,
    answers: Receiver<Result<Vec<Vector>>>,
    thread: Option<JoinHandle<()>>,
    limit: Duration,
}

impl Gpu {
    fn start<W: FnMut(&Rows) -> Result<Vec<Vector>>>(limit: Duration, open: impl FnOnce() -> Result<W> + Send + 'static) -> Gpu {
        let (ask, asked) = channel::<Rows>();
        let (answer, answers) = channel();
        let thread = std::thread::spawn(move || {
            let mut work = match open() {
                Ok(work) => work,
                Err(error) => {
                    let _ = answer.send(Err(error));
                    return;
                }
            };
            for rows in asked {
                if answer.send(work(&rows)).is_err() {
                    return;
                }
            }
        });
        Gpu { ask: Some(ask), answers, thread: Some(thread), limit }
    }

    fn run(&mut self, rows: Rows) -> Result<Vec<Vector>> {
        // When the thread has ended, its last answer says why.
        let _ = self.ask.as_ref().context("the GPU is still in use")?.send(rows);
        match self.answers.recv_timeout(self.limit) {
            Ok(result) => result.context("the GPU failed"),
            Err(RecvTimeoutError::Timeout) => {
                self.thread = None;
                bail!("the GPU did not answer in {:?}", self.limit)
            }
            Err(RecvTimeoutError::Disconnected) => bail!("the GPU thread ended"),
        }
    }
}

impl Drop for Gpu {
    /// Waits for a healthy thread to close its session, so it never does so while the program exits.
    fn drop(&mut self) {
        self.ask = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(session: &mut Session, rows: &Rows) -> Result<Vec<Vector>> {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut ids = vec![0i64; rows.len() * width];
    let mut mask = vec![0i64; rows.len() * width];
    for (at, row) in rows.iter().enumerate() {
        ids[at * width..][..row.len()].copy_from_slice(row);
        mask[at * width..][..row.len()].fill(1);
    }
    let shape = [rows.len(), width];
    // The model also takes pictures, video and sound: give it none.
    let none = || Tensor::<f32>::from_array(([0usize, 512], Vec::new()));
    let output = session.run(ort::inputs![
        "input_ids" => Tensor::from_array((shape, ids))?,
        "attention_mask" => Tensor::from_array((shape, mask))?,
        "image_features" => none()?,
        "video_features" => none()?,
        "audio_features" => none()?,
    ])?;
    let (shape, data) = output["sentence_embedding"].try_extract_tensor::<f32>()?;
    let size = shape[1] as usize;
    Ok(data.chunks_exact(size).map(|vector| unit(&vector[..DIMENSIONS])).collect())
}

impl Embedder for Model {
    fn embed(&mut self, texts: &[String]) -> Result<Vec<Vector>> {
        let rows = texts.iter().map(|text| self.tokens(text)).collect::<Result<Vec<_>>>()?;
        // Rows of like length share a batch, because each is padded to the longest.
        let mut order: Vec<usize> = (0..rows.len()).collect();
        order.sort_by_key(|&at| rows[at].len());
        let mut out = vec![vec![]; rows.len()];
        let mut rest = order.as_slice();
        while !rest.is_empty() {
            let fits = rest.iter().enumerate().take_while(|(at, row)| (at + 1) * rows[**row].len() <= BATCH_TOKENS).count();
            let (batch, later) = rest.split_at(fits.max(1));
            rest = later;
            let vectors = self.run(batch.iter().map(|&at| rows[at].clone()).collect())?;
            for (&at, vector) in batch.iter().zip(vectors) {
                out[at] = vector;
            }
        }
        Ok(out)
    }
}

fn open_session(path: &Path, gpu: bool) -> Result<Session> {
    let builder = Session::builder(environment()?)?;
    let mut builder = if gpu {
        gpu_only(builder)?
    } else {
        // Left to itself, ONNX Runtime hands parts to CoreML on a Mac, which cannot run this model.
        let builder = builder.with_auto_device(AutoDevicePolicy::PreferCPU).map_err(ort::Error::<()>::from)?;
        match cpu_limit() {
            Some(cpus) => builder.with_intra_threads(cpus).map_err(ort::Error::<()>::from)?,
            None => builder,
        }
    };
    Ok(builder.commit_from_file(path)?)
}

/// How many CPUs a container may use, when that is fewer than the machine has. ONNX Runtime sees
/// only the machine: it would start more threads than may run, and Linux would keep pausing them all.
fn cpu_limit() -> Option<usize> {
    let allowed = std::thread::available_parallelism().ok()?.get();
    let machine = std::fs::read_to_string("/proc/cpuinfo").ok()?.lines().filter(|line| line.starts_with("processor")).count();
    (allowed < machine).then_some(allowed)
}

#[cfg(target_os = "macos")]
fn gpu_only(builder: SessionBuilder) -> Result<SessionBuilder> {
    Ok(builder.with_execution_providers([ort::ep::WebGPU::default().build().error_on_failure()]).map_err(ort::Error::<()>::from)?)
}

#[cfg(not(target_os = "macos"))]
fn gpu_only(_: SessionBuilder) -> Result<SessionBuilder> {
    anyhow::bail!("twin uses the GPU on a Mac only")
}

fn environment() -> Result<&'static Environment> {
    static ENVIRONMENT: OnceLock<Environment> = OnceLock::new();
    if let Some(environment) = ENVIRONMENT.get() {
        return Ok(environment);
    }
    // ONNX Runtime builds from Microsoft report usage unless told not to. Ours has no
    // telemetry compiled in; this keeps it off if that ever changes.
    let built = ort::init().with_telemetry(false).build()?;
    Ok(ENVIRONMENT.get_or_init(|| built))
}

fn unit(vector: &[f32]) -> Vector {
    let length = vector.iter().map(|value| value * value).sum::<f32>().sqrt().max(f32::MIN_POSITIVE);
    vector.iter().map(|value| value / length).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gpu_that_stops_answering_is_left_behind() {
        let mut gpu = Gpu::start(Duration::from_millis(50), || {
            Ok(|_: &Rows| {
                std::thread::sleep(Duration::from_secs(60));
                Ok(vec![])
            })
        });
        let started = std::time::Instant::now();
        assert!(gpu.run(vec![vec![1]]).unwrap_err().to_string().contains("did not answer"));
        drop(gpu);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_gpu_that_does_not_start_says_why() {
        let mut gpu = Gpu::start(Duration::from_secs(5), || if true { Err(anyhow!("no adapter")) } else { Ok(|_: &Rows| Ok(vec![])) });
        assert!(format!("{:#}", gpu.run(vec![vec![1]]).unwrap_err()).contains("no adapter"));
    }
}

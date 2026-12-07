use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::stream::StreamExt;
use sha1::{Digest, Sha1};
use sha2::Sha256;
use tokio::time::sleep;

#[derive(Debug, Clone, Copy)]
pub enum HashKind {
    Sha1,
    Sha256,
}

#[derive(Debug, Clone)]
pub struct DownloadJob {
    pub url: String,
    pub dest: PathBuf,
    pub expected_hash: Option<(HashKind, String)>,
}

const USER_AGENT: &str = "NexusLauncher/0.1.0";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RETRIES: u32 = 2;
const BACKOFFS: [u64; 2] = [1, 2];

pub fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| e.to_string())
}

fn hash_hex<T: Digest>(mut hasher: T, reader: &mut impl std::io::Read) -> Result<String, String> {
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let bytes: &[u8] = digest.as_slice();
    let mut hex = String::with_capacity(bytes.len() * 2);
    for i in 0..bytes.len() {
        hex.push_str(&format!("{:02x}", bytes[i]));
    }
    Ok(hex)
}

pub fn verify_file_hash(path: &Path, kind: HashKind, expected_hex: &str) -> Result<bool, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let computed = match kind {
        HashKind::Sha1 => hash_hex(Sha1::new(), &mut file)?,
        HashKind::Sha256 => hash_hex(Sha256::new(), &mut file)?,
    };
    Ok(computed == expected_hex.trim().to_lowercase())
}

async fn perform_download(client: &reqwest::Client, job: &DownloadJob, part_path: &Path) -> Result<(), String> {
    if let Some(parent) = part_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
        }
    }

    let mut file = std::fs::File::create(part_path).map_err(|e| format!("failed to create {}: {e}", part_path.display()))?;
    let response = client
        .get(&job.url)
        .send()
        .await
        .map_err(|e| format!("network error downloading {}: {e}", job.url))?;
    let status = response.status();
    if !status.is_success() {
        let _ = std::fs::remove_file(part_path);
        return Err(format!("HTTP {} from {}", status.as_u16(), job.url));
    }

    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("download stream error: {e}"))?;
        if let Err(e) = std::io::Write::write_all(&mut file, &chunk).and_then(|_| std::io::Write::flush(&mut file)) {
            let _ = std::fs::remove_file(part_path);
            return Err(format!("failed to write {}: {e}", part_path.display()));
        }
    }

    drop(file);
    Ok(())
}

pub async fn download_file(client: &reqwest::Client, job: &DownloadJob) -> Result<(), String> {
    if let Ok(metadata) = std::fs::metadata(&job.dest) {
        if metadata.is_file() && metadata.len() > 0 {
            let valid = match job.expected_hash.clone() {
                Some((kind, hex)) => verify_file_hash(&job.dest, kind, hex.as_str()).unwrap_or(false),
                None => true,
            };
            if valid {
                return Ok(());
            }
        }
    }

    let mut part_os = job.dest.as_os_str().to_os_string();
    part_os.push(".part");
    let part_path = PathBuf::from(part_os);

    let mut last_error = String::from("download failed");

    for attempt in 0..=MAX_RETRIES {
        match perform_download(client, job, &part_path).await {
            Ok(()) => {
                let verified = match job.expected_hash.clone() {
                    Some((kind, hex)) => verify_file_hash(&part_path, kind, &hex)?,
                    None => true,
                };
                if !verified {
                    let _ = std::fs::remove_file(&part_path);
                    return Err(format!("hash mismatch for {}", job.dest.display()));
                }
                std::fs::rename(&part_path, &job.dest).map_err(|e| format!("failed to move into place {}: {e}", job.dest.display()))?;
                return Ok(());
            }
            Err(error) => {
                last_error = error;
                if attempt == MAX_RETRIES {
                    break;
                }
                sleep(Duration::from_secs(BACKOFFS[attempt as usize])).await;
            }
        }
    }

    Err(last_error)
}

pub async fn download_batch<F>(client: &reqwest::Client, jobs: Vec<DownloadJob>, max_concurrent: usize, on_progress: F) -> Result<(), String>
where
    F: Fn(usize, usize) + Send + Sync + 'static,
{
    let semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(max_concurrent.clamp(1, 6)));
    let completed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let total = jobs.len();
    let on_progress = std::sync::Arc::new(on_progress);
    let mut handles = Vec::new();

    for job in jobs {
        let client = client.clone();
        let semaphore = std::sync::Arc::clone(&semaphore);
        let completed = std::sync::Arc::clone(&completed);
        let on_progress = std::sync::Arc::clone(&on_progress);
        let job = job.clone();
        handles.push(tokio::spawn(async move {
            let _permit = semaphore.acquire().await.expect("semaphore acquire failed");
            let result = download_file(&client, &job).await;
            drop(_permit);
            let done = completed.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let on_progress: &F = &*on_progress;
            on_progress(done, total);
            result
        }));
    }

    let mut failure = None;
    for handle in handles {
        if let Ok(Err(error)) = handle.await {
            failure = Some(error);
        }
    }

    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_temp_file(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join("nexus_launcher_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn verify_file_hash_sha1() {
        let path = write_temp_file("nexus_downloader_sha1.bin", b"nexus launcher");
        let expected = {
            let mut hasher = Sha1::new();
            hasher.update(b"nexus launcher");
            let digest = hasher.finalize();
            let mut hex = String::with_capacity(40);
            for i in 0..digest.as_slice().len() {
                hex.push_str(&format!("{:02x}", digest.as_slice()[i]));
            }
            hex
        };
        assert!(verify_file_hash(&path, HashKind::Sha1, &expected).unwrap());
        assert!(!verify_file_hash(&path, HashKind::Sha256, &expected).unwrap());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn verify_file_hash_sha256() {
        let path = write_temp_file("nexus_downloader_sha256.bin", b"nexus launcher");
        let expected = {
            let mut hasher = Sha256::new();
            hasher.update(b"nexus launcher");
            let digest = hasher.finalize();
            let mut hex = String::with_capacity(64);
            for i in 0..digest.as_slice().len() {
                hex.push_str(&format!("{:02x}", digest.as_slice()[i]));
            }
            hex
        };
        assert!(verify_file_hash(&path, HashKind::Sha256, &expected).unwrap());
        assert!(!verify_file_hash(&path, HashKind::Sha1, &expected).unwrap());
        let _ = std::fs::remove_file(&path);
    }
}

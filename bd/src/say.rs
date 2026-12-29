//! `bd say-ipa`: read IPA aloud with Amazon Polly, the way ipa-reader.com does
//! (anonymous Cognito identity -> SigV4-presigned Polly URL -> afplay).
//! HTTP goes through the system `curl`, so no TLS stack is linked into `bd`.
use anyhow::{bail, Context, Result};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const REGION: &str = "us-west-2";
const POOL_ID: &str = "us-west-2:42521701-f77a-4555-8b1c-e160ad0210da";
const REFERER: &str = "https://ipa-reader.com/";
const HOST: &str = "polly.us-west-2.amazonaws.com";
const CURL: &str = "/usr/bin/curl";

fn hmac(key: &[u8], msg: &str) -> Vec<u8> {
    // HMAC accepts keys of any length, so new_from_slice cannot fail.
    let mut m = Hmac::<Sha256>::new_from_slice(key)
        .unwrap_or_else(|_| unreachable!("HMAC takes any key length"));
    m.update(msg.as_bytes());
    m.finalize().into_bytes().to_vec()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn signing_key(secret: &str, date: &str, region: &str, service: &str) -> Vec<u8> {
    let k = hmac(format!("AWS4{secret}").as_bytes(), date);
    let k = hmac(&k, region);
    let k = hmac(&k, service);
    hmac(&k, "aws4_request")
}

fn uri_encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                o.push(b as char)
            }
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

/// (yyyymmdd, yyyymmddThhmmssZ) for a unix time.
fn amz_time(secs: u64) -> (String, String) {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // civil-from-days (Howard Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let date = format!("{y:04}{m:02}{d:02}");
    let full = format!(
        "{date}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    );
    (date, full)
}

/// SigV4 query-string presigned GET for Polly SynthesizeSpeech.
fn presign(ak: &str, sk: &str, token: &str, ssml: &str, voice: &str, secs: u64) -> String {
    let (date, stamp) = amz_time(secs);
    let scope = format!("{date}/{REGION}/polly/aws4_request");
    let mut q: Vec<(String, String)> = vec![
        ("OutputFormat".into(), "mp3".into()),
        ("SampleRate".into(), "16000".into()),
        ("Text".into(), ssml.into()),
        ("TextType".into(), "ssml".into()),
        ("VoiceId".into(), voice.into()),
        ("X-Amz-Algorithm".into(), "AWS4-HMAC-SHA256".into()),
        ("X-Amz-Credential".into(), format!("{ak}/{scope}")),
        ("X-Amz-Date".into(), stamp.clone()),
        ("X-Amz-Expires".into(), "3600".into()),
        ("X-Amz-Security-Token".into(), token.into()),
        ("X-Amz-SignedHeaders".into(), "host".into()),
    ];
    q.sort();
    let query: String = q
        .iter()
        .map(|(k, v)| format!("{}={}", uri_encode(k), uri_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let empty = hex(&Sha256::digest(b""));
    let canonical = format!("GET\n/v1/speech\n{query}\nhost:{HOST}\n\nhost\n{empty}");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let sig = hex(&hmac(&signing_key(sk, &date, REGION, "polly"), &to_sign));
    format!("https://{HOST}/v1/speech?{query}&X-Amz-Signature={sig}")
}

fn curl_json(target: &str, body: &Value) -> Result<Value> {
    // -q (which must come first) ignores the user's ~/.curlrc
    let out = Command::new(CURL)
        .args([
            "-q",
            "-sS",
            "--fail-with-body",
            "--max-time",
            "15",
            "-X",
            "POST",
        ])
        .args(["-H", "Content-Type: application/x-amz-json-1.1"])
        .args([
            "-H",
            &format!("X-Amz-Target: AWSCognitoIdentityService.{target}"),
        ])
        .args(["-d", &body.to_string()])
        .arg(format!("https://cognito-identity.{REGION}.amazonaws.com/"))
        .stderr(Stdio::inherit())
        .output()
        .context("running curl")?;
    if !out.status.success() {
        bail!(
            "cognito {target} failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Whether `say_ipa` plays the audio after downloading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Playback {
    /// Play the audio with `afplay`.
    Play,
    /// Only download it.
    Skip,
}

/// Deletes its file on drop unless it is a file the user asked to keep.
struct AudioFile {
    path: PathBuf,
    keep: bool,
    /// Open handle of a temp file `bd` created itself, which curl writes to.
    handle: Option<File>,
}

impl AudioFile {
    fn new(path: PathBuf, keep: bool) -> Self {
        Self {
            path,
            keep,
            handle: None,
        }
    }

    /// A new file in `dir`, removed on drop. `dir` may be shared (`/tmp`), so the name is
    /// random and an existing file or symlink of that name is never opened.
    fn temp(dir: &Path) -> Result<Self> {
        let path = dir.join(format!("bd-ipa-{}.mp3", uuid::Uuid::new_v4().simple()));
        let handle = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("creating {}", path.display()))?;
        Ok(Self {
            path,
            keep: false,
            handle: Some(handle),
        })
    }
}

impl Drop for AudioFile {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Run `afplay` on the file and fail if it cannot start or exits non-zero.
fn afplay(path: &Path) -> Result<()> {
    let st = Command::new("/usr/bin/afplay")
        .arg(path)
        .status()
        .context("running afplay")?;
    if !st.success() {
        bail!("afplay failed ({st})");
    }
    Ok(())
}

/// GET `url` into `to`. A temp file is written through its open handle, so curl never opens
/// its path. The URL holds the session token and signature, so curl reads it from
/// stdin, which keeps it out of the process list.
fn download(curl: &str, url: &str, to: &AudioFile) -> Result<()> {
    let referer = format!("Referer: {REFERER}");
    let mut command = Command::new(curl);
    command
        .args(["-q", "-sS", "--fail", "--max-time", "20"])
        .args(["-H", &referer]);
    match &to.handle {
        Some(file) => command.stdout(file.try_clone().context("opening the audio file")?),
        None => command.arg("-o").arg(&to.path),
    };
    let mut child = command
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .context("running curl")?;
    // dropping the handle closes the pipe, which ends curl's config
    let sent = child
        .stdin
        .take()
        .context("curl has no stdin")?
        .write_all(format!("url = \"{url}\"\n").as_bytes());
    if !child.wait().context("running curl")?.success() {
        bail!("downloading audio failed");
    }
    sent.context("sending the request to curl")
}

/// Speak `ipa` with Polly voice `voice`; save to `out` if given (kept), else a temp file removed afterwards.
pub fn say_ipa(ipa: &str, voice: &str, out: Option<&Path>, playback: Playback) -> Result<()> {
    let file = match out {
        Some(p) => AudioFile::new(p.to_path_buf(), true),
        None => AudioFile::temp(&std::env::temp_dir())?,
    };
    let id = curl_json("GetId", &json!({"IdentityPoolId": POOL_ID}))?;
    let id = id["IdentityId"].as_str().context("no IdentityId")?;
    let c = curl_json("GetCredentialsForIdentity", &json!({"IdentityId": id}))?;
    let c = &c["Credentials"];
    let (ak, sk, tok) = (
        c["AccessKeyId"].as_str().context("no AccessKeyId")?,
        c["SecretKey"].as_str().context("no SecretKey")?,
        c["SessionToken"].as_str().context("no SessionToken")?,
    );
    let esc = ipa
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;");
    let ssml = format!("<speak><phoneme alphabet='ipa' ph='{esc}'></phoneme></speak>");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let url = presign(ak, sk, tok, &ssml, voice, now);
    download(CURL, &url, &file)?;
    if playback == Playback::Play {
        afplay(&file.path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_key_matches_aws_docs() {
        // Example from the AWS SigV4 documentation (iam / us-east-1 / 20150830).
        let k = signing_key(
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "20150830",
            "us-east-1",
            "iam",
        );
        assert_eq!(
            hex(&k),
            "c4afb1cc5771d871763a393e44b703571b55cc28424d1a5e86da6ed3c154a4b9"
        );
    }

    #[test]
    fn time_format() {
        assert_eq!(amz_time(1440892800).1, "20150830T000000Z");
        assert_eq!(amz_time(1709210096).1, "20240229T123456Z");
    }

    fn scratch(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("bd-say-{}-{name}.mp3", std::process::id()));
        std::fs::write(&p, b"audio").unwrap();
        p
    }

    /// An empty directory, without what an earlier run with the same pid left behind.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bd-say-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn a_scratch_dir_drops_what_an_earlier_run_left() {
        let old = scratch_dir("leftover").join("old");
        std::fs::write(&old, b"audio").unwrap();
        let dir = scratch_dir("leftover");
        assert!(!old.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn user_out_file_survives_the_guard() {
        let p = scratch("keep");
        drop(AudioFile::new(p.clone(), true));
        assert!(p.exists());
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn temp_file_is_removed_when_the_guard_drops() {
        let p = scratch("tmp");
        drop(AudioFile::new(p.clone(), false));
        assert!(!p.exists());
    }

    #[test]
    fn the_download_url_goes_to_curl_on_stdin_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("curl");
        let fake = dir.join("curl");
        let script = "#!/bin/sh\nd=$(dirname \"$0\")\nprintf '%s\\n' \"$@\" > \"$d/args\"\ncat > \"$d/stdin\"\n";
        std::fs::write(&fake, script).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let url = "https://example.invalid/speech?X-Amz-Security-Token=secret";
        // another test's fork may briefly hold the new script open, so starting it is retried
        let ran = (0..100).any(|_| {
            let to = AudioFile::new(dir.join("a.mp3"), true);
            download(fake.to_str().unwrap(), url, &to)
                .map_err(|_| std::thread::sleep(std::time::Duration::from_millis(20)))
                .is_ok()
        });
        assert!(ran);
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert!(
            args.starts_with("-q\n") && !args.contains("secret"),
            "{args}"
        );
        let config = std::fs::read_to_string(dir.join("stdin")).unwrap();
        assert_eq!(config, format!("url = \"{url}\"\n"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn curl_reads_the_url_from_its_config_and_reports_failure() {
        let from = scratch("from");
        let to = AudioFile::new(from.with_extension("out"), true);
        let url = file_url(&from);
        download(CURL, &url, &to).unwrap();
        assert_eq!(std::fs::read(&to.path).unwrap(), b"audio");
        std::fs::remove_file(&from).unwrap();
        std::fs::remove_file(&to.path).unwrap();
        assert!(download(CURL, &url, &to).is_err());
    }

    fn file_url(path: &Path) -> String {
        let path = path
            .to_str()
            .unwrap()
            .split('/')
            .map(uri_encode)
            .collect::<Vec<_>>()
            .join("/");
        format!("file://{path}")
    }

    #[test]
    fn temp_download_fills_the_file_and_removes_it() {
        let from = scratch("temp-from");
        let to = AudioFile::temp(&std::env::temp_dir()).unwrap();
        let path = to.path.clone();
        download(CURL, &file_url(&from), &to).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"audio");
        drop(to);
        assert!(!path.exists());
        std::fs::remove_file(&from).unwrap();
    }

    #[test]
    fn temp_download_never_writes_through_a_symlink() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = scratch_dir("link");
        let (victim, from) = (dir.join("victim"), dir.join("from"));
        std::fs::write(&victim, b"precious").unwrap();
        std::fs::write(&from, b"audio").unwrap();
        // the name `bd` used to take, which another account could plant first
        let old = dir.join(format!("bd-ipa-{}.mp3", std::process::id()));
        symlink(&victim, &old).unwrap();
        let to = AudioFile::temp(&dir).unwrap();
        assert_ne!(to.path, old);
        assert_ne!(to.path, AudioFile::temp(&dir).unwrap().path);
        let mode = std::fs::metadata(&to.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
        // even a link swapped in after the file was made is not followed
        std::fs::remove_file(&to.path).unwrap();
        symlink(&victim, &to.path).unwrap();
        download(CURL, &file_url(&from), &to).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn encoding() {
        assert_eq!(uri_encode("<a b='é'>"), "%3Ca%20b%3D%27%C3%A9%27%3E");
    }
}

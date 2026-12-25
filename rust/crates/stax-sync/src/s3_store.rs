//! Shards in a bucket: Amazon S3 and whatever speaks its language, like
//! Cloudflare R2, Backblaze B2 and MinIO (`stax sync init --endpoint`).
//!
//! As [`crate::ssh_store`] leaves the connection to the user's `ssh`, this leaves
//! it to their `aws` program: it knows their accounts and signs the requests, and
//! staxtrace never sees a credential. What it is given is encrypted already.

use std::path::PathBuf;

use crate::bucket::{ObjectNotFound, ObjectStore, StoreError, s3_full_key, s3_strip_prefix};
use crate::ssh_store::{RemoteInvocation, Transport, TransportFailure, spawn};

/// A bucket, and the folder in it.
pub struct S3ObjectStore<T: Transport> {
    bucket: String,
    folder: String,
    endpoint: Option<String>,
    timeout: u64,
    transport: T,
}

/// Runs the user's `aws`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AwsProgram;

impl Transport for AwsProgram {
    fn run(
        &self,
        invocation: &RemoteInvocation,
        stdin: Option<&[u8]>,
    ) -> Result<(i32, Vec<u8>, Vec<u8>), TransportFailure> {
        let mut argv = invocation.argv.clone();
        argv[0] = program();
        // Its newer versions add checksums that not every other storage takes.
        // Whether a shard is whole is checked after decrypting it.
        let env = [
            ("AWS_PAGER", ""),
            ("AWS_REQUEST_CHECKSUM_CALCULATION", "when_required"),
            ("AWS_RESPONSE_CHECKSUM_VALIDATION", "when_required"),
        ];
        spawn(
            &argv,
            &env,
            stdin,
            invocation.timeout_secs,
            crate::ssh_store::MAX_TRANSPORT_OUTPUT,
        )
    }
}

/// `aws`, or where it usually is: the dashboard's service has a short `PATH`.
fn program() -> String {
    let on_path = std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .any(|dir| dir.join("aws").is_file() || dir.join("aws.exe").is_file())
    });
    if on_path {
        return "aws".to_owned();
    }
    let home = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin"));
    ["/opt/homebrew/bin", "/usr/local/bin"]
        .into_iter()
        .map(PathBuf::from)
        .chain(home)
        .map(|dir| dir.join("aws"))
        .find(|path| path.is_file())
        .map_or_else(
            || "aws".to_owned(),
            |path| path.to_string_lossy().into_owned(),
        )
}

/// Whether a bucket and an endpoint can be handed to `aws`.
///
/// # Errors
/// What is wrong with them.
pub fn check(bucket: &str, endpoint: Option<&str>) -> Result<(), String> {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    if bucket.starts_with(['-', '.']) || !bucket.chars().all(allowed) {
        return Err(format!("'{bucket}' can't be the name of a bucket"));
    }
    if let Some(endpoint) = endpoint
        && !(endpoint.starts_with("https://") || endpoint.starts_with("http://"))
    {
        return Err(format!(
            "the endpoint has to start with https:// or http://, not '{endpoint}'"
        ));
    }
    Ok(())
}

impl<T: Transport> S3ObjectStore<T> {
    /// The store in `folder` of `bucket`, reached through `transport`.
    ///
    /// # Errors
    /// [`check`]'s.
    pub fn new(
        bucket: &str,
        folder: &str,
        endpoint: Option<&str>,
        timeout: u64,
        transport: T,
    ) -> Result<Self, String> {
        check(bucket, endpoint)?;
        Ok(Self {
            bucket: bucket.to_owned(),
            folder: folder.to_owned(),
            endpoint: endpoint.map(str::to_owned),
            timeout,
            transport,
        })
    }

    fn url(&self, key: &str) -> String {
        format!("s3://{}/{}", self.bucket, s3_full_key(&self.folder, key))
    }

    fn run(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
        let mut argv: Vec<String> = std::iter::once("aws")
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect();
        if let Some(endpoint) = &self.endpoint {
            argv.extend(["--endpoint-url".to_owned(), endpoint.clone()]);
        }
        let invocation = RemoteInvocation {
            argv,
            stdin: stdin.is_some(),
            timeout_secs: self.timeout,
        };
        match self.transport.run(&invocation, stdin) {
            Ok((0, out, _)) => Ok(out),
            Ok((code, _, err)) => {
                let err = String::from_utf8_lossy(&err).trim().to_owned();
                Err(if err.is_empty() {
                    format!("aws ended with {code}")
                } else {
                    err
                })
            }
            Err(TransportFailure::Timeout) => {
                Err(format!("aws did not finish within {} s", self.timeout))
            }
            Err(TransportFailure::Spawn(why)) => Err(format!(
                "could not run aws ({why}); s3:// needs the AWS command line program"
            )),
        }
    }
}

impl<T: Transport> ObjectStore for S3ObjectStore<T> {
    fn put(&mut self, key: &str, data: &[u8]) -> Result<(), StoreError> {
        let url = self.url(key);
        self.run(&["s3", "cp", "--only-show-errors", "-", &url], Some(data))
            .map(drop)
            .map_err(|err| StoreError::Transport(format!("could not write {key}: {err}")))
    }

    fn get(&mut self, key: &str) -> Result<Vec<u8>, StoreError> {
        let url = self.url(key);
        self.run(&["s3", "cp", "--only-show-errors", &url, "-"], None)
            .map_err(|err| {
                if err.contains("(404)") || err.contains("NoSuchKey") {
                    StoreError::NotFound(ObjectNotFound(key.to_owned()))
                } else {
                    StoreError::Transport(format!("could not read {key}: {err}"))
                }
            })
    }

    fn list(&mut self, prefix: &str) -> Result<Vec<String>, StoreError> {
        let failed =
            |err: String| StoreError::Transport(format!("could not list the bucket: {err}"));
        let within = s3_full_key(&self.folder, prefix);
        let out = self
            .run(
                &[
                    "s3api",
                    "list-objects-v2",
                    "--bucket",
                    &self.bucket,
                    "--prefix",
                    &within,
                    "--query",
                    "Contents[].Key",
                    "--output",
                    "json",
                ],
                None,
            )
            .map_err(failed)?;
        // `null`, or nothing at all, when no object is there.
        let keys: Option<Vec<String>> = if out.iter().all(u8::is_ascii_whitespace) {
            None
        } else {
            serde_json::from_slice(&out).map_err(|err| failed(err.to_string()))?
        };
        let mut keys: Vec<String> = keys
            .unwrap_or_default()
            .iter()
            .filter(|key| key.starts_with(&within))
            .map(|key| s3_strip_prefix(&self.folder, key))
            .collect();
        keys.sort_unstable();
        Ok(keys)
    }

    fn delete(&mut self, key: &str) -> Result<(), StoreError> {
        let url = self.url(key);
        self.run(&["s3", "rm", "--only-show-errors", &url], None)
            .map(drop)
            .map_err(|err| StoreError::Transport(format!("could not remove {key}: {err}")))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Answers what it is told to, and keeps what it was asked.
    struct Stand {
        answer: (i32, &'static str, &'static str),
        asked: RefCell<Vec<Vec<String>>>,
    }

    impl Transport for &Stand {
        fn run(
            &self,
            invocation: &RemoteInvocation,
            _stdin: Option<&[u8]>,
        ) -> Result<(i32, Vec<u8>, Vec<u8>), TransportFailure> {
            self.asked.borrow_mut().push(invocation.argv.clone());
            let (code, out, err) = self.answer;
            Ok((code, out.into(), err.into()))
        }
    }

    fn stand(code: i32, out: &'static str, err: &'static str) -> Stand {
        Stand {
            answer: (code, out, err),
            asked: RefCell::default(),
        }
    }

    fn store<'a>(stand: &'a Stand, endpoint: Option<&str>) -> S3ObjectStore<&'a Stand> {
        S3ObjectStore::new("totals", "me", endpoint, 5, stand).expect("a store")
    }

    #[test]
    fn it_asks_the_aws_program() {
        let aws = stand(0, "", "");
        let mut there = store(&aws, Some("https://r2.example"));
        there.put("v1/a/manifest.age", b"x").unwrap();
        there.delete("v1/a/shards/b.age").unwrap();
        let asked: Vec<String> = aws.asked.borrow().iter().map(|a| a.join(" ")).collect();
        assert_eq!(
            asked,
            [
                "aws s3 cp --only-show-errors - s3://totals/me/v1/a/manifest.age \
                 --endpoint-url https://r2.example",
                "aws s3 rm --only-show-errors s3://totals/me/v1/a/shards/b.age \
                 --endpoint-url https://r2.example",
            ]
        );
    }

    #[test]
    fn a_listing_has_the_keys_without_the_folder() {
        let aws = stand(
            0,
            r#"["me/v1/b/manifest.age", "me/v1/a/manifest.age", "other/v1/x"]"#,
            "",
        );
        assert_eq!(
            store(&aws, None).list("v1/").unwrap(),
            ["v1/a/manifest.age", "v1/b/manifest.age"]
        );
        for empty in ["null\n", ""] {
            let aws = stand(0, empty, "");
            assert!(store(&aws, None).list("v1/").unwrap().is_empty());
        }
    }

    #[test]
    fn missing_is_not_the_same_as_out_of_reach() {
        let gone = "fatal error: An error occurred (404) when calling the HeadObject operation: \
                    Key \"me/v1/a\" does not exist";
        let aws = stand(1, "", gone);
        assert!(matches!(
            store(&aws, None).get("v1/a"),
            Err(StoreError::NotFound(_))
        ));
        let aws = stand(255, "", "Unable to locate credentials.");
        let err = store(&aws, None).get("v1/a").unwrap_err().to_string();
        assert_eq!(err, "could not read v1/a: Unable to locate credentials.");
    }

    #[test]
    fn nothing_that_reads_like_an_option_is_passed_on() {
        assert!(check("--profile", None).is_err());
        assert!(check("a b", None).is_err());
        assert!(check("totals", Some("--no-verify-ssl")).is_err());
        assert!(check("totals.of-mine", Some("http://127.0.0.1:9000")).is_ok());
    }
}

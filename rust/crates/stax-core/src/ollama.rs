//! Asks a model in the user's Ollama and waits for the whole answer.
//!
//! The dashboard's chat has a client of its own that passes the words on as they
//! come, and [`crate::ask`] has one for embeddings.

use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{TcpStream, ToSocketAddrs as _};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::ask::{endpoints_from_env, split_http_base};

/// The context to ask for, in tokens. On most machines Ollama's own default is
/// 4,096. Everything asks for the same, because Ollama loads a model again when it
/// changes.
pub const CONTEXT_TOKENS: u32 = 16_384;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest silence allowed. A large model takes minutes to load.
const SILENCE: Duration = Duration::from_secs(300);

/// How often the caller is asked whether to go on.
const STEP: Duration = Duration::from_millis(250);

/// The longest line accepted from the server.
const MAX_LINE: usize = 16 << 20;

/// Why there is no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    /// There is no Ollama or no model to ask. The next question gets no answer either.
    NoModel(String),
    /// The model was asked, but what came back is of no use.
    NoAnswer(String),
    /// The caller no longer wants it.
    Stopped,
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoModel(why) | Self::NoAnswer(why) => out.write_str(why),
            Self::Stopped => out.write_str("stopped"),
        }
    }
}

impl std::error::Error for Trouble {}

/// A model the server offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    /// Its name, like `qwen3:8b`.
    pub name: String,
    /// The host it runs on, if the server only passes on what it is asked: such a
    /// model is in the list like the others.
    pub elsewhere: Option<String>,
    /// Whether it can answer in words. One for embeddings can't.
    pub answers: bool,
}

impl Model {
    fn read(entry: &Value) -> Option<Self> {
        let name = entry.get("name")?.as_str()?.to_owned();
        let host = entry.get("remote_host").and_then(Value::as_str);
        let tag = name.rsplit_once(':').map_or("", |(_, tag)| tag);
        let elsewhere = match host.filter(|host| !host.is_empty()) {
            Some(host) => Some(host.to_owned()),
            // Versions before the field was there name them like this.
            None if tag == "cloud" || tag.ends_with("-cloud") => Some("ollama.com".to_owned()),
            None => None,
        };
        let answers = match entry.get("capabilities").and_then(Value::as_array) {
            Some(can) => can.iter().any(|can| can == "completion"),
            None => !name.contains("embed"),
        };
        Some(Self {
            name,
            elsewhere,
            answers,
        })
    }
}

/// What a model is able to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Skills {
    /// How many tokens it can deal with at most, if the server says so.
    pub context: Option<u32>,
    /// Whether it can ask for tools to be run.
    pub tools: bool,
}

/// The whole answer of a model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reply {
    /// What it said.
    pub text: String,
    /// What it thought before, if it is a model that does.
    pub thought: String,
    /// The tools it wants run.
    pub calls: Vec<Value>,
    /// The tokens it read.
    pub input_tokens: i64,
    /// The tokens it wrote.
    pub output_tokens: i64,
    /// Whether it had to stop before the end, at the limit of tokens.
    pub cut: bool,
}

/// An Ollama server.
#[derive(Debug, Clone)]
pub struct Server {
    base: String,
    key: Option<String>,
}

impl Server {
    /// The one the environment names, else the one on this machine.
    #[must_use]
    pub fn from_env() -> Self {
        let (base, key) = endpoints_from_env().swap_remove(0);
        Self { base, key }
    }

    /// The one at `http://host[:port]`.
    #[must_use]
    pub fn at(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
            key: None,
        }
    }

    /// The models it offers, the newest first.
    ///
    /// # Errors
    /// When it doesn't answer.
    pub fn models(&self) -> Result<Vec<Model>, Trouble> {
        let mut answer = self.send("GET", "/api/tags", "", &|| false)?;
        let listed: Value = serde_json::from_slice(&answer.rest()?)
            .map_err(|_| Trouble::NoModel(format!("{} is not an Ollama server", self.base)))?;
        let models = listed.get("models").and_then(Value::as_array);
        Ok(models
            .into_iter()
            .flatten()
            .filter_map(Model::read)
            .collect())
    }

    /// The name of the model to ask: `wanted`, else the newest one that can answer.
    ///
    /// One that runs on another host is only taken when `elsewhere_too` is set, as
    /// it gets to read whatever it is asked about.
    ///
    /// # Errors
    /// When there is no such model.
    pub fn choose(&self, wanted: Option<&str>, elsewhere_too: bool) -> Result<String, Trouble> {
        let models = self.models()?;
        let no = |why: String| Err(Trouble::NoModel(why));
        let Some(wanted) = wanted else {
            let fits =
                |model: &&Model| model.answers && (elsewhere_too || model.elsewhere.is_none());
            return match models.iter().find(fits) {
                Some(model) => Ok(model.name.clone()),
                None if models.iter().any(|model| model.elsewhere.is_some()) => no(
                    "Ollama has only models that run on other computers. Get one that runs here, \
                     for example with `ollama pull qwen3`."
                        .to_owned(),
                ),
                None => no(
                    "Ollama has no model yet. Get one, for example with `ollama pull qwen3`."
                        .to_owned(),
                ),
            };
        };
        let latest = format!("{wanted}:latest");
        let named = |model: &&Model| model.name == wanted || model.name == latest;
        match models.iter().find(named) {
            None => {
                let has: Vec<&str> = models.iter().map(|model| model.name.as_str()).collect();
                no(format!(
                    "Ollama has no model {wanted}. Get it with `ollama pull {wanted}`{}.",
                    if has.is_empty() {
                        String::new()
                    } else {
                        format!(", or use one of these: {}", has.join(", "))
                    }
                ))
            }
            Some(Model {
                name,
                elsewhere: Some(host),
                ..
            }) if !elsewhere_too => no(format!(
                "{name} runs on {host}, so the session would leave this computer."
            )),
            Some(model) => Ok(model.name.clone()),
        }
    }

    /// What `model` is able to do.
    ///
    /// # Errors
    /// When the server doesn't answer or doesn't have it.
    pub fn skills(&self, model: &str) -> Result<Skills, Trouble> {
        let asked = json!({"model": model}).to_string();
        let mut answer = self.send("POST", "/api/show", &asked, &|| false)?;
        let about: Value = serde_json::from_slice(&answer.rest()?)
            .map_err(|_| Trouble::NoModel(format!("{} is not an Ollama server", self.base)))?;
        // Under the name of the kind of model, like `qwen3.context_length`.
        let context = about.get("model_info").and_then(Value::as_object);
        let context = context.into_iter().flatten().find_map(|(name, value)| {
            let tokens = name
                .ends_with(".context_length")
                .then(|| value.as_u64())??;
            u32::try_from(tokens).ok()
        });
        let can = about.get("capabilities").and_then(Value::as_array);
        Ok(Skills {
            context,
            tools: can.into_iter().flatten().any(|can| can == "tools"),
        })
    }

    /// Ask, and wait until the answer is complete. `request` is what
    /// `POST /api/chat` takes. `stop` is asked again and again whether to give up.
    ///
    /// # Errors
    /// When there is no complete answer.
    pub fn ask(&self, mut request: Value, stop: &dyn Fn() -> bool) -> Result<Reply, Trouble> {
        // In pieces, so that a long answer isn't taken for silence.
        request["stream"] = Value::from(true);
        if request.pointer("/options/num_ctx").is_none() {
            request["options"]["num_ctx"] = Value::from(CONTEXT_TOKENS);
        }
        let mut answer = self.send("POST", "/api/chat", &request.to_string(), stop)?;
        let mut reply = Reply::default();
        while let Some(line) = answer.line()? {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let piece: Value = serde_json::from_slice(&line)
                .map_err(|_| Trouble::NoAnswer("Ollama's answer could not be read".to_owned()))?;
            if let Some(why) = piece.get("error") {
                return Err(Trouble::NoAnswer(format!("Ollama: {}", plain(why))));
            }
            let said = |key: &str| {
                let text = piece.pointer(&format!("/message/{key}"));
                text.and_then(Value::as_str).unwrap_or_default()
            };
            reply.text.push_str(said("content"));
            reply.thought.push_str(said("thinking"));
            if let Some(calls) = piece
                .pointer("/message/tool_calls")
                .and_then(Value::as_array)
            {
                reply.calls.extend(calls.iter().cloned());
            }
            if piece.get("done") == Some(&Value::Bool(true)) {
                let tokens = |key: &str| piece.get(key).and_then(Value::as_i64).unwrap_or(0);
                reply.input_tokens = tokens("prompt_eval_count");
                reply.output_tokens = tokens("eval_count");
                reply.cut = piece.get("done_reason") == Some(&json!("length"));
                return Ok(reply);
            }
        }
        Err(Trouble::NoAnswer(
            "Ollama broke off in the middle of the answer".to_owned(),
        ))
    }

    /// Send a request and read the head of what comes back.
    fn send<'s>(
        &self,
        method: &str,
        path: &str,
        body: &str,
        stop: &'s dyn Fn() -> bool,
    ) -> Result<Answer<'s>, Trouble> {
        let Some((host, port, prefix)) = split_http_base(&self.base) else {
            return Err(Trouble::NoModel(format!(
                "{} can't be asked: the address of Ollama has to start with http://",
                self.base
            )));
        };
        let nobody = || {
            Trouble::NoModel(format!(
                "Nothing answers at {}. Is Ollama running?",
                self.base
            ))
        };
        // `localhost` is two addresses on most machines, and Ollama listens on one.
        let mut stream = (host.trim_matches(['[', ']']), port)
            .to_socket_addrs()
            .map_err(|_| nobody())?
            .find_map(|address| TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).ok())
            .ok_or_else(nobody)?;

        // HTTP/1.0 gets the answer as it is, up to the end of the connection. Later
        // versions cut it into chunks.
        let mut head = format!(
            "{method} {prefix}{path} HTTP/1.0\r\nHost: {host}:{port}\r\nAccept: */*\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(key) = &self.key {
            head.push_str(&format!("Authorization: Bearer {key}\r\n"));
        }
        head.push_str("\r\n");
        let sent = stream
            .set_read_timeout(Some(STEP))
            .and_then(|()| stream.set_write_timeout(Some(SILENCE)))
            .and_then(|()| stream.write_all(head.as_bytes()))
            .and_then(|()| stream.write_all(body.as_bytes()));
        sent.map_err(|err| Trouble::NoAnswer(format!("Ollama could not be asked: {err}")))?;

        let mut answer = Answer {
            stream,
            stop,
            read: Vec::new(),
        };
        let status = answer.head()?;
        if status < 300 {
            return Ok(answer);
        }
        let said = answer.rest()?;
        let why = match serde_json::from_slice::<Value>(&said) {
            Ok(said) if said.get("error").is_some() => plain(&said["error"]),
            _ => format!("it answered with the status {status}"),
        };
        let why = format!("Ollama: {why}");
        Err(match status {
            401 | 403 | 404 => Trouble::NoModel(why),
            _ => Trouble::NoAnswer(why),
        })
    }
}

/// A text without the quotes of JSON.
fn plain(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// What the server sends back.
struct Answer<'s> {
    stream: TcpStream,
    stop: &'s dyn Fn() -> bool,
    /// What came and wasn't looked at yet.
    read: Vec<u8>,
}

impl Answer<'_> {
    /// Wait for more. `false` at the end.
    fn more(&mut self) -> Result<bool, Trouble> {
        let began = Instant::now();
        let mut piece = [0_u8; 16 << 10];
        loop {
            if (self.stop)() {
                return Err(Trouble::Stopped);
            }
            match self.stream.read(&mut piece) {
                Ok(0) => return Ok(false),
                Ok(_) if self.read.len() > MAX_LINE => {
                    return Err(Trouble::NoAnswer("Ollama's answer has no end".to_owned()));
                }
                Ok(length) => {
                    self.read.extend_from_slice(&piece[..length]);
                    return Ok(true);
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    if began.elapsed() > SILENCE {
                        return Err(Trouble::NoAnswer(format!(
                            "Ollama said nothing for {} minutes",
                            SILENCE.as_secs() / 60
                        )));
                    }
                }
                Err(err) => {
                    return Err(Trouble::NoAnswer(format!("Ollama went away: {err}")));
                }
            }
        }
    }

    /// The next line. `None` when there are no more.
    fn line(&mut self) -> Result<Option<Vec<u8>>, Trouble> {
        let mut looked_at = 0;
        loop {
            if let Some(at) = self.read[looked_at..]
                .iter()
                .position(|byte| *byte == b'\n')
            {
                let mut line: Vec<u8> = self.read.drain(..=looked_at + at).collect();
                line.truncate(line.trim_ascii_end().len());
                return Ok(Some(line));
            }
            looked_at = self.read.len();
            if !self.more()? {
                let last = std::mem::take(&mut self.read);
                return Ok((!last.is_empty()).then_some(last));
            }
        }
    }

    /// Everything up to the end.
    fn rest(&mut self) -> Result<Vec<u8>, Trouble> {
        while self.more()? {}
        Ok(std::mem::take(&mut self.read))
    }

    /// The status, with all of the head read.
    fn head(&mut self) -> Result<u16, Trouble> {
        let first = self.line()?.unwrap_or_default();
        let status = std::str::from_utf8(&first)
            .ok()
            .filter(|line| line.starts_with("HTTP/"))
            .and_then(|line| line.split_ascii_whitespace().nth(1)?.parse().ok())
            .ok_or_else(|| {
                Trouble::NoModel(format!("this is not an Ollama server: {}", {
                    String::from_utf8_lossy(&first)
                        .chars()
                        .take(80)
                        .collect::<String>()
                }))
            })?;
        while self.line()?.is_some_and(|line| !line.is_empty()) {}
        Ok(status)
    }
}

/// For tests: an Ollama that says what it is told to.
#[doc(hidden)]
pub mod stand_in {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    /// It listens until the tests are over.
    #[derive(Debug, Clone)]
    pub struct StandIn {
        /// Its address.
        pub base: String,
        asked: Arc<Mutex<Vec<Value>>>,
    }

    impl StandIn {
        /// One that offers `models` and answers the questions with `answers` in turn,
        /// the last one again and again: a status and a body. What a model is able to
        /// do is in its entry: `context_length` and `capabilities`.
        ///
        /// # Panics
        /// When there is no port for it.
        #[must_use]
        pub fn new(models: &Value, answers: Vec<(u16, String)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
            let base = format!("http://{}", listener.local_addr().expect("its address"));
            let asked = Arc::new(Mutex::new(Vec::new()));
            let (heard, models) = (Arc::clone(&asked), models.clone());
            let listed = json!({"models": models}).to_string();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let mut lines = BufReader::new(stream);
                    let (mut first, mut line, mut length) = (String::new(), String::new(), 0);
                    let _ = lines.read_line(&mut first);
                    while lines.read_line(&mut line).is_ok_and(|read| read > 2) {
                        let name = line.to_ascii_lowercase();
                        if let Some(value) = name.strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap_or(0);
                        }
                        line.clear();
                    }
                    let mut body = vec![0; length];
                    let _ = lines.read_exact(&mut body);
                    let (status, said) = if first.starts_with("GET /api/tags ") {
                        (200, listed.clone())
                    } else if first.starts_with("POST /api/show ") {
                        let wanted: Value = serde_json::from_slice(&body).unwrap_or_default();
                        let model = models.as_array().into_iter().flatten();
                        let model = model.into_iter().find(|has| has["name"] == wanted["model"]);
                        let model = model.cloned().unwrap_or_default();
                        let about = json!({
                            "model_info": {"any.context_length": model["context_length"]},
                            "capabilities": model["capabilities"],
                        });
                        (200, about.to_string())
                    } else {
                        let mut heard = heard.lock().expect("no test failed here");
                        let nth = heard.len().min(answers.len() - 1);
                        heard.push(serde_json::from_slice(&body).unwrap_or_default());
                        answers[nth].clone()
                    };
                    let stream = lines.get_mut();
                    let _ = write!(stream, "HTTP/1.0 {status} So\r\nX-Is: a test\r\n\r\n{said}");
                }
            });
            Self { base, asked }
        }

        /// One with one model of its own, `stand-in:latest`, that says `texts` in turn.
        #[must_use]
        pub fn saying(texts: &[&str]) -> Self {
            let answers = texts.iter().map(|text| (200, lines(text))).collect();
            Self::new(&json!([{"name": "stand-in:latest"}]), answers)
        }

        /// What was asked so far.
        ///
        /// # Panics
        /// When a test failed in the middle of asking.
        #[must_use]
        pub fn asked(&self) -> Vec<Value> {
            self.asked.lock().expect("no test failed here").clone()
        }
    }

    /// `text` as Ollama sends it: in pieces, one on each line.
    #[must_use]
    pub fn lines(text: &str) -> String {
        let half = text.char_indices().nth(text.chars().count() / 2);
        let (start, end) = text.split_at(half.map_or(0, |(at, _)| at));
        let mut out = String::new();
        for piece in [start, end] {
            let message = json!({"role": "assistant", "content": piece});
            out.push_str(&json!({"message": message, "done": false}).to_string());
            out.push('\n');
        }
        let done = json!({"message": {"role": "assistant", "content": ""}, "done": true,
            "done_reason": "stop", "prompt_eval_count": 1200, "eval_count": 34});
        out + &done.to_string() + "\n"
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::net::TcpListener;

    use super::stand_in::{StandIn, lines};
    use super::*;

    const GO_ON: &dyn Fn() -> bool = &|| false;

    fn why(trouble: Result<impl std::fmt::Debug, Trouble>) -> String {
        trouble.expect_err("no answer").to_string()
    }

    #[test]
    fn an_answer_is_put_together_from_its_lines() {
        let server = StandIn::new(
            &json!([]),
            vec![(
                200,
                format!(
                    "{}\n\n{}",
                    json!({"message": {"thinking": "Hm. ", "tool_calls": [{"function": {"name": "ls"}}]}}),
                    lines("Grüße, done.")
                ),
            )],
        );
        let reply = Server::at(&server.base)
            .ask(json!({"model": "m", "options": {"temperature": 0}}), GO_ON)
            .expect("an answer");
        assert_eq!(
            reply,
            Reply {
                text: "Grüße, done.".to_owned(),
                thought: "Hm. ".to_owned(),
                calls: vec![json!({"function": {"name": "ls"}})],
                input_tokens: 1200,
                output_tokens: 34,
                cut: false,
            }
        );
        // The model gets room to read, whatever its default is.
        assert_eq!(
            server.asked(),
            [json!({"model": "m", "stream": true,
                "options": {"temperature": 0, "num_ctx": CONTEXT_TOKENS}})]
        );
    }

    #[test]
    fn a_model_says_what_it_is_able_to_do() {
        let server = StandIn::new(
            &json!([
                {"name": "big", "context_length": 40960, "capabilities": ["completion", "tools"]},
                {"name": "plain"},
            ]),
            vec![(200, lines("yes"))],
        );
        let skills = |model| Server::at(&server.base).skills(model).expect("an answer");
        let (big, plain) = (skills("big"), skills("plain"));
        assert_eq!((big.context, big.tools), (Some(40960), true));
        assert_eq!((plain.context, plain.tools), (None, false));
    }

    #[test]
    fn half_an_answer_is_none() {
        let whole = lines("yes");
        let server = StandIn::new(
            &json!([]),
            vec![
                (200, whole.lines().next().unwrap_or_default().to_owned()),
                (200, "<html>".to_owned()),
                (200, json!({"error": "out of memory"}).to_string()),
                (500, json!({"error": "the model crashed"}).to_string()),
                (404, json!({"error": "model 'm' not found"}).to_string()),
                (200, whole.replace("\"stop\"", "\"length\"")),
            ],
        );
        let ask = || Server::at(&server.base).ask(json!({"model": "m"}), GO_ON);
        assert_eq!(why(ask()), "Ollama broke off in the middle of the answer");
        assert_eq!(why(ask()), "Ollama's answer could not be read");
        assert_eq!(why(ask()), "Ollama: out of memory");
        assert_eq!(
            ask(),
            Err(Trouble::NoAnswer("Ollama: the model crashed".to_owned()))
        );
        assert_eq!(
            ask(),
            Err(Trouble::NoModel("Ollama: model 'm' not found".to_owned()))
        );
        assert!(ask().expect("an answer").cut);
    }

    #[test]
    fn without_a_server_there_is_no_model() {
        let nobody = Server::at("http://127.0.0.1:1/");
        assert_eq!(
            nobody.models(),
            Err(Trouble::NoModel(
                "Nothing answers at http://127.0.0.1:1. Is Ollama running?".to_owned()
            ))
        );
        assert_eq!(
            why(Server::at("https://example.com").models()),
            "https://example.com can't be asked: the address of Ollama has to start with http://"
        );
    }

    #[test]
    fn whoever_gives_up_does_not_wait_for_the_model() {
        // It takes the question and never answers.
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let server = Server::at(&format!(
            "http://{}",
            listener.local_addr().expect("address")
        ));
        let times = Cell::new(0);
        let stop = || times.replace(times.get() + 1) == 2;
        let began = Instant::now();
        assert_eq!(
            server.ask(json!({"model": "m"}), &stop),
            Err(Trouble::Stopped)
        );
        assert!(began.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn a_model_that_runs_elsewhere_is_only_taken_when_asked_for() {
        let models = json!([
            {"name": "big:cloud"},
            {"name": "other", "remote_host": "https://example.com:443"},
            {"name": "nomic-embed-text:latest"},
            {"name": "vectors", "capabilities": ["embedding"]},
            {"name": "small:latest", "capabilities": ["completion", "tools"]},
            {"name": "older:7b"},
        ]);
        let server = Server::at(&StandIn::new(&models, Vec::new()).base);
        assert_eq!(server.choose(None, false).as_deref(), Ok("small:latest"));
        assert_eq!(server.choose(None, true).as_deref(), Ok("big:cloud"));
        assert_eq!(
            server.choose(Some("small"), false).as_deref(),
            Ok("small:latest")
        );
        assert_eq!(
            server.choose(Some("older:7b"), false).as_deref(),
            Ok("older:7b")
        );
        assert_eq!(server.choose(Some("other"), true).as_deref(), Ok("other"));
        assert_eq!(
            why(server.choose(Some("other"), false)),
            "other runs on https://example.com:443, so the session would leave this computer."
        );
        assert!(why(server.choose(Some("big:cloud"), false)).starts_with("big:cloud runs on"));
        assert!(why(server.choose(Some("gone"), false)).starts_with(
            "Ollama has no model gone. Get it with `ollama pull gone`, or use one of these: big"
        ));
    }

    #[test]
    fn no_model_of_its_own_is_said_as_it_is() {
        let choose = |models: Value| {
            let server = Server::at(&StandIn::new(&models, Vec::new()).base);
            why(server.choose(None, false))
        };
        assert!(choose(json!([])).starts_with("Ollama has no model yet."));
        assert!(
            choose(json!([{"name": "big:120b-cloud"}]))
                .starts_with("Ollama has only models that run on other computers.")
        );
    }
}

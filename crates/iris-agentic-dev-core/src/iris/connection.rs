//! IRIS connection types and Atelier REST API fingerprinting.

use std::fmt;

/// Issues #101 / #102: an Atelier call that came back with a non-2xx status, carried as a
/// TYPED error instead of an opaque `anyhow` string.
///
/// Before this, every consumer re-guessed what "PUT doc failed: HTTP 401 Unauthorized" meant
/// and they disagreed — `iris_production` said INTEROP_ERROR, `iris_table_info` said
/// IRIS_EXECUTE_ERROR, `iris_test` said TEST_EXECUTION_ERROR. Three tools, three codes, one
/// cause. The query path was worse: it never looked at the status at all, so a 401 (whose body
/// is not JSON) and a 404 (whose body is ZERO bytes) both surfaced as "error decoding
/// response body" with the status destroyed.
///
/// `message` is the human text — deliberately byte-identical to the string each site used to
/// `bail!`, so nothing that reads these messages moves. `status` and `url` are the new part:
/// the tool layer downcasts (see [`atelier_status`]) and can finally ask "is the NAMESPACE
/// why this 404 happened" without re-parsing prose.
#[derive(Debug, Clone)]
pub struct AtelierHttpError {
    pub status: u16,
    pub url: String,
    /// Response body, trimmed and truncated — Atelier puts real diagnostics here on a 400.
    pub body: String,
    message: String,
}

impl AtelierHttpError {
    pub fn new(
        status: reqwest::StatusCode,
        url: impl Into<String>,
        body: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status: status.as_u16(),
            url: url.into(),
            body: body.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for AtelierHttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AtelierHttpError {}

/// `Some` when this `anyhow::Error` is an Atelier non-2xx response, `None` for a transport
/// failure, a SQL error, or anything else. The tool layer's one entry point to the status.
pub fn atelier_status(err: &anyhow::Error) -> Option<&AtelierHttpError> {
    err.downcast_ref::<AtelierHttpError>()
}

/// Issue #390: IRIS answered the request, RAN the code, and reported an error of its OWN — carried
/// as a TYPED error so the tool layer can tell that apart from a transport failure.
///
/// The distinction already existed at the boundary ([`QueryOutcome::IrisError`] against
/// [`QueryOutcome::HttpError`] and [`QueryOutcome::NonJson`]) and was then COLLAPSED into an
/// untyped `anyhow` string whose only discriminant was a message prefix. Nothing read that prefix,
/// so `iris_execute` could not ask "did IRIS run this?", routed the answer into the docker-exec
/// fallback, and reported `DOCKER_REQUIRED` — advising the caller to "verify /api/atelier" for a
/// call where /api/atelier had answered **HTTP 200** with the whole diagnosis in it. Re-reading
/// prose to recover a kind is the shape #102 had to remove from this file once already.
///
/// `text` is the WHOLE human message and `Display` is exactly it, so what a reader gets from
/// `e.to_string()` is unchanged in kind and, on the no-compile-diagnosis path, byte-for-byte the
/// `bail!` this replaced ("the generated SqlProc failed: …").
#[derive(Debug, Clone)]
pub struct IrisReportedError {
    pub text: String,
}

impl fmt::Display for IrisReportedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for IrisReportedError {}

/// `Some` when IRIS itself reported this failure, `None` for a transport fault, a non-2xx status, a
/// non-JSON body, or anything else. The tool layer's one entry point to that distinction, and the
/// counterpart of [`atelier_status`].
///
/// A `Some` here means the request reached IRIS, IRIS executed it, and IRIS put its own diagnosis in
/// the response — so for nearly all of them a second transport is not a second opinion and cannot be
/// a remedy.
///
/// There is ONE exception, and the first version of this doc denied it: a `<MAXSTRING>` raised
/// inside the generated wrapper's own capture accumulation (`tools::maxstring_origin`'s
/// `ServerCapture` — the frame is `[z]Execute+N^IrisDevTmp.*`, which is `build_exec_class`'s
/// `Execute()` concatenating the whole captured device file into one IRIS local). The string that
/// overflowed there is THIS SERVER'S, not the caller's, and [`IrisConnection::execute`] pipes
/// `docker exec … iris session` stdout into a Rust `String` with no IRIS single-string limit — so
/// for that frame, and only that frame, the docker leg really can return the output. This function
/// stays a pure kind test; the exception belongs to the caller that owns the fallback.
pub fn iris_reported(err: &anyhow::Error) -> Option<&IrisReportedError> {
    err.downcast_ref::<IrisReportedError>()
}

/// Did this `docker exec` fail WITHOUT saying anything? (#362's shape, one layer below the tools.)
///
/// [`IrisConnection::execute`] discarded the child's exit status, so a `docker exec` that failed —
/// missing or stopped container, daemon down, permission denied — came back as `Ok("")` with
/// `stderr` already sent to `/dev/null`. `skills_tools::classify_skills_payload` documents that and
/// defends against it by knowing that every skills read ends in a `write`; the generic path cannot
/// know that, so `iris_execute` reported "the script ran and produced no output" for a leg that
/// never ran at all. The exit status is the ONLY thing that separates those two empties, and it was
/// the one value being thrown away.
///
/// NARROW on purpose. A non-zero exit WITH output is left alone: `iris session` can exit non-zero
/// for an abort whose text is on stdout, and that text is the answer — `runtime_abort_line` already
/// reads it, and turning it into an `Err` would DROP it. Only "exited badly and said nothing" is a
/// failure here, which is exactly the case that is indistinguishable from success today.
///
/// #507: `stderr` is docker's own account, which went to `/dev/null`. It names the case: a
/// container that does not exist (`No such container: <name>`) or one that is stopped
/// (`container <id> is not running`), whose remedies differ.
pub(crate) fn docker_exec_failure(
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> Option<String> {
    if exit_code == Some(0) || !stdout.trim().is_empty() {
        return None;
    }
    let said: String = stderr.trim().chars().take(300).collect();
    let docker_said = if said.is_empty() {
        String::new()
    } else {
        format!(" Docker said: {said}")
    };
    if said.contains("No such container") {
        return Some(format!(
            "the IRIS_CONTAINER container does not exist, so the code was NOT run: check the name \
             with `docker ps -a`. This is not an empty result from IRIS.{docker_said}"
        ));
    }
    if said.contains("is not running") {
        return Some(format!(
            "the IRIS_CONTAINER container exists but is stopped, so the code was NOT run: start \
             it (`docker start <name>`). This is not an empty result from IRIS.{docker_said}"
        ));
    }
    Some(match exit_code {
        Some(c) => format!(
            "docker exec exited {c} and produced no output, so the code was NOT run: check that \
             the IRIS_CONTAINER container exists and is running (`docker ps`). This is not an \
             empty result from IRIS.{docker_said}"
        ),
        None => "docker exec was killed by a signal and produced no output, so the code was NOT \
                 run. This is not an empty result from IRIS."
            .to_string(),
    })
}

/// The prefix of the error [`IrisConnection::execute_for`] returns when the terminal asked for a
/// user name, for callers that name it in their envelope.
pub const DOCKER_LOGIN_REQUIRED: &str = "DOCKER_LOGIN_REQUIRED";

/// The containers whose terminal asked for a user name in this process, with the refusal: the
/// docker leg is not tried again for them until the server restarts.
static DOCKER_LOGIN_REFUSED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, String>>,
> = std::sync::LazyLock::new(Default::default);

/// Did the terminal ask for a user name instead of running the code? (I-3, iris-legacy-kit,
/// Caché 2018.1 work.)
///
/// `iris session` logs in by the OS user only where the terminal service allows OS
/// authentication. Elsewhere — the 2018.1 container images, and most Caché installations — it
/// prompts `Username:`, and the piped code is read as a user name and a password: `Access Denied`
/// three times, the run's own lines consumed as credentials, and nothing run. The output was then
/// parsed as the run's: iris_test answered NO_RUNNABLE_TESTS after 13 s. Measured on IRIS 2018.1.2:
/// `Username: ` / `Password: ` / `Access Denied`, after the banner.
///
/// Read on the RAW output: a prompt before the first `Username:` means the session logged in, and
/// the words are the run's own output.
pub(crate) fn docker_login_refused(raw: &str) -> Option<String> {
    let mut asked = false;
    for line in raw.lines().map(str::trim) {
        if is_bare_prompt_line(line) {
            return None;
        }
        if line.starts_with("Username:") {
            asked = true;
            break;
        }
    }
    if !asked || !raw.contains("Access Denied") {
        return None;
    }
    Some(format!(
        "{DOCKER_LOGIN_REQUIRED}: the container's terminal asked for a user name (it does not \
         log in by the OS user), so docker exec ran NOTHING. Run over HTTP: remove `container` \
         from .iris-agentic-dev.toml or unset IRIS_CONTAINER. Or allow OS authentication for the \
         terminal service (%Service_Terminal; %Service_Console on Windows)."
    ))
}

/// Whether a failed `execute_via_generator` attempt is worth repeating: a 5xx or a transport
/// fault, never a 4xx and never a deterministic IRIS error.
///
/// #362: the 5xx arm reads the STATUS. It used to ask whether the error's Display text contained
/// `"HTTP 5"` — a dependency on wording, which is the shape #102 had to fix once already in this
/// same file.
///
/// This is deliberately extracted rather than left inline, because the change is **invisible to a
/// behavioural test**: every 5xx message this file builds ("PUT doc failed: HTTP 503", "compile
/// HTTP 502", "query HTTP 500") happens to contain `"HTTP 5"` today, so both spellings agree on
/// every input the code can currently produce, and reverting it would survive any end-to-end
/// assertion. What it protects against is a reworded message silently switching retries off — the
/// failure the query step was already in when #362 was filed. The unit tests pin it by
/// constructing the case a reword produces, which is the only way to tell the two apart.
pub(crate) fn retryable_attempt(err: &anyhow::Error) -> bool {
    // #576: a request that may have STARTED the user's code is never repeated. The transport
    // text below ("error sending request") is exactly what a client timeout on the request that
    // runs a 40 s suite looks like, so reading the text alone re-sent the suite every 30 s.
    //
    // #599: a caller that declared itself read-only gets its dropped connection back as a
    // `ReadInterrupted`, decided by the type and never by its text. A broken connection is
    // repeated (the code changes nothing); a read that ran out of time is not, because asking
    // again would most likely run out of time again and triple the wait.
    if let Some(read) = err.downcast_ref::<ReadInterrupted>() {
        return read.connection_broke;
    }
    if run_may_still_be_going(err) {
        return false;
    }
    if let Some(atelier) = atelier_status(err) {
        return atelier.status >= 500;
    }
    let msg = err.to_string();
    msg.contains("error sending request")
        || msg.contains("connection refused")
        || msg.contains("timed out")
}

/// #576: the request that RUNS the caller's code (the SELECT of the generated SqlProc, or the
/// `docker exec` session) got no reply. The code may have started and may still be running inside
/// IRIS, so this is neither "IRIS unreachable" nor a failure that is safe to repeat: a retry or a
/// second transport would start the same work again alongside the first.
///
/// Its text deliberately carries no transport wording ("error sending request", "timed out"), so
/// a caller that classifies by message cannot turn it back into IRIS_UNREACHABLE.
#[derive(Debug)]
pub struct RunMayStillBeGoing {
    pub text: String,
}

impl std::fmt::Display for RunMayStillBeGoing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for RunMayStillBeGoing {}

/// Whether `err` is a [`RunMayStillBeGoing`].
pub fn run_may_still_be_going(err: &anyhow::Error) -> bool {
    err.downcast_ref::<RunMayStillBeGoing>().is_some()
}

/// Type a transport failure on the request that runs the code. A refused connection means the
/// request never reached IRIS, so that one stays an ordinary (retryable) error.
fn run_may_still_be_going_error(
    e: reqwest::Error,
    run_timeout: Option<std::time::Duration>,
) -> anyhow::Error {
    if e.is_connect() {
        return anyhow::Error::new(e);
    }
    let text = if e.is_timeout() {
        match run_timeout {
            Some(t) => format!(
                "no reply from IRIS within {}s to the call that runs the code, so it may still be \
                 running",
                t.as_secs()
            ),
            None => "no reply from IRIS within the client's default wait to the call that runs \
                     the code, so it may still be running"
                .to_string(),
        }
    } else {
        "the connection broke while IRIS was running the code, so it may still be running"
            .to_string()
    };
    anyhow::Error::new(RunMayStillBeGoing { text })
}

/// #599: who is asking the generator to run code. Only a caller that runs code the USER wrote, or
/// that changes something, needs the #576 rule that a request which reached IRIS is never sent
/// twice. A read declares itself with [`IrisConnection::execute_via_generator_read_only`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunKind {
    /// Runs user code or writes: never repeated once the run request is sent.
    UserCode,
    /// Reads only, so repeating it is safe.
    ReadOnly,
}

/// #599: a read-only call's run request got no usable reply. Unlike [`RunMayStillBeGoing`] it
/// says nothing about code still running, because the code changes nothing.
#[derive(Debug)]
pub struct ReadInterrupted {
    pub text: String,
    /// True when the connection broke (repeated); false when the wait ran out (not repeated).
    pub connection_broke: bool,
}

impl std::fmt::Display for ReadInterrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for ReadInterrupted {}

/// Type a transport failure on a read-only call's run request. A refused connection never reached
/// IRIS, so it keeps its ordinary (retryable) form, as it does for [`run_may_still_be_going_error`].
fn read_interrupted_error(
    e: reqwest::Error,
    run_timeout: Option<std::time::Duration>,
) -> anyhow::Error {
    if e.is_connect() {
        return anyhow::Error::new(e);
    }
    if e.is_timeout() {
        let wait = match run_timeout {
            Some(t) => format!("within {}s", t.as_secs()),
            None => "within the client's default wait".to_string(),
        };
        return anyhow::Error::new(ReadInterrupted {
            text: format!(
                "IRIS gave no reply {wait} to this read-only call. The call changes nothing, so \
                 asking again is safe; it was not repeated automatically because a read that ran \
                 out of time would most likely run out again"
            ),
            connection_broke: false,
        });
    }
    anyhow::Error::new(ReadInterrupted {
        text: "the connection to IRIS broke during this read-only call, and asking again (up to 3 \
               attempts in all) did not get an answer either. The call changes nothing, so asking \
               again later is safe"
            .to_string(),
        connection_broke: true,
    })
}

/// The error for a failed run request, by who asked (#599).
fn run_request_error(
    e: reqwest::Error,
    run_timeout: Option<std::time::Duration>,
    kind: RunKind,
) -> anyhow::Error {
    match kind {
        RunKind::UserCode => run_may_still_be_going_error(e, run_timeout),
        RunKind::ReadOnly => read_interrupted_error(e, run_timeout),
    }
}

/// What a TIMEOUT envelope says about a run that may still be going.
pub const RUN_MAY_STILL_BE_GOING_HINT: &str =
    "The call stopped waiting; the code may STILL BE RUNNING inside IRIS, and nothing was \
     started a second time. Side effects already applied are not rolled back. Check what it \
     did (for a test suite: SELECT TOP 1 ID, DateTime FROM %UnitTest_Result.TestInstance ORDER \
     BY ID DESC, where an empty DateTime is a run not finished) before sending \
     it again.";

/// Trim and cut a response body to `max` CHARACTERS (not bytes — a cut inside a UTF-8
/// sequence would panic).
pub(crate) fn truncate_body(body: &str, max: usize) -> String {
    body.trim().chars().take(max).collect()
}

/// What an Atelier `/action/query` response actually says.
///
/// #105: this used to be TWO readers. `IrisConnection::query` had the careful one; the `iris_query`
/// tool had its own copy, and the copy drifted — it checked the HTTP status before the
/// body (throwing away the `ERROR #16002` text Atelier puts in a 400) and parsed with
/// `unwrap_or_default()`, so a 200 carrying HTML answered `success:true` with zero rows.
/// The two tools gave different answers to the same malformed response. One reader means
/// they cannot, while each caller still renders the outcome in its own envelope.
#[derive(Debug)]
pub(crate) enum QueryOutcome {
    /// Parsed body with no `status.errors` and a successful status.
    Rows(serde_json::Value),
    /// Atelier reported its own error in `status.errors` — a deterministic SQL/Atelier
    /// failure. Wins over the HTTP status whatever that status is (see below).
    IrisError(String),
    /// Non-2xx with nothing in `status.errors` to explain it.
    HttpError {
        status: reqwest::StatusCode,
        snippet: String,
    },
    /// 2xx whose body is not JSON — a proxy error page, an HTML login redirect. NOT an
    /// empty result set, which is what `unwrap_or_default()` silently turned it into.
    /// The status rides along so a caller can report WHICH success code lied.
    NonJson {
        status: reqwest::StatusCode,
        snippet: String,
    },
}

/// BODY FIRST, then the status. Reading `resp.json()` alone destroyed the status — a 401
/// body is not JSON and a missing-namespace 404 body is ZERO bytes, so every caller saw
/// "error decoding response body" and IRIS's actual answer was gone.
///
/// The ordering is mandatory, not stylistic. Atelier puts REAL diagnostics in the body of
/// some non-2xx responses: a malformed query POST returns HTTP 400 carrying
/// `{"status":{"errors":[{"error":"ERROR #16002: Invalid JSON Content",...}]}}`. A
/// status-first `if !status.is_success()` would swap one uninformative error for another.
/// `status.errors` therefore wins over the HTTP status whatever that status is, so
/// SQL_ERROR and the #16002 text keep coming through byte-for-byte. (A bad SELECT is not
/// even this case — it returns 200 with status.errors.)
pub(crate) fn interpret_query_response(status: reqwest::StatusCode, text: &str) -> QueryOutcome {
    let parsed = serde_json::from_str::<serde_json::Value>(text).ok();
    if let Some(body) = &parsed {
        if let Some(errs) = body["status"]["errors"].as_array() {
            if !errs.is_empty() {
                let msg = errs[0]["error"].as_str().unwrap_or("Atelier query error");
                return QueryOutcome::IrisError(msg.to_string());
            }
        }
    }
    if !status.is_success() {
        return QueryOutcome::HttpError {
            status,
            snippet: truncate_body(text, 500),
        };
    }
    match parsed {
        Some(body) => QueryOutcome::Rows(body),
        None => QueryOutcome::NonJson {
            status,
            snippet: truncate_body(text, 200),
        },
    }
}

/// Why a generated SqlProc's query reply carried no readable captured output.
///
/// A KIND, not a message prefix. This file has had to un-stringify a discriminant twice already
/// (#102 removed prose-sniffing, #390 re-typed an error whose only discriminant was its wording),
/// and the caller here needs to name the shape it got without parsing its own text back.
/// What a DELETE of an Atelier document actually achieved.
///
/// HTTP 200 is not the answer on its own. A locked or checked-out document is refused with a
/// **200** and the diagnosis in `status.errors` (ERROR #5845); `tools/doc.rs:2080` has read it
/// that way for a long time and says so in a comment. The generator's own delete read neither
/// half — it sent the request and returned `Ok(())` — so a refused delete and a completed one
/// were the same event. That is this repo's house bug: a failure answered as a negative fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeleteOutcome {
    /// The document is not there any more: a clean 2xx, or a 404, which is the same outcome
    /// reached by a different route.
    Gone,
    /// IRIS answered 2xx and refused in the envelope, in its own words.
    Refused(String),
    /// A non-2xx that is not a 404. Nothing is known about the document.
    HttpError(u16),
}

impl DeleteOutcome {
    /// Whether the document can be treated as deleted. Only `Gone` may disarm a [`ScratchGuard`]:
    /// on anything else the class may still be compiled in the namespace, and one extra DELETE is
    /// cheaper than a leak.
    pub(crate) fn is_gone(&self) -> bool {
        matches!(self, Self::Gone)
    }

    /// Text for the warning. Every variant names itself, so a log line cannot read as "deleted".
    pub(crate) fn why(&self) -> String {
        match self {
            Self::Gone => "deleted".to_string(),
            Self::Refused(e) => format!("IRIS refused the delete: {e}"),
            Self::HttpError(s) => format!("HTTP {s}"),
        }
    }
}

/// Read a DELETE reply. Takes the raw body text because a 200 can carry a refusal.
pub(crate) fn delete_outcome(status: reqwest::StatusCode, body: &str) -> DeleteOutcome {
    // The 404 is tested BEFORE `is_success`: an absent document is exactly what the delete
    // wanted, and a second attempt cannot improve on it.
    if status.as_u16() == 404 {
        return DeleteOutcome::Gone;
    }
    if !status.is_success() {
        return DeleteOutcome::HttpError(status.as_u16());
    }
    // A 200 whose body is not JSON is taken as success, matching the sibling at tools/doc.rs:2080
    // (`r.json().await.unwrap_or_default()`). Deliberate parity, not an oversight: this reads the
    // two shapes that are KNOWN to carry a refusal and does not invent a third.
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    match parsed["status"]["errors"].as_array() {
        Some(errs) if !errs.is_empty() => DeleteOutcome::Refused(
            errs[0]["error"]
                .as_str()
                .unwrap_or("delete refused with no text")
                .to_string(),
        ),
        _ => DeleteOutcome::Gone,
    }
}

/// Deletes the generator's scratch class when the future that created it never reaches its own
/// delete.
///
/// The case this exists for is `tokio::time::timeout`. Four call sites in `tools/mod.rs` wrap
/// `execute_via_generator` (iris_test twice, iris_coverage, iris_execute), and an elapsed timeout
/// drops the future where it stands — after the PUT and the compile have already succeeded, with
/// the `SELECT` still in flight. An early `?` return after the PUT is the same event by another
/// name. Upstream found 78,183 leaked classes in one namespace; 15 were sitting in namespace APP
/// on the local instance when this was triaged.
///
/// `Drop` is synchronous and this crate builds reqwest without the `blocking` feature, so the
/// DELETE has to go out on a runtime. The ambient one is used when there is one — the timeout
/// case, where the runtime outlives the dropped future. Only a drop with no runtime at all falls
/// back to a thread with its own.
struct ScratchGuard {
    /// `Some` while the class may still exist. A guard still holding it on drop sends the DELETE.
    pending: Option<PendingDelete>,
}

/// Everything the DELETE needs, owned, because `Drop` cannot borrow from the dropped future.
struct PendingDelete {
    url: String,
    username: String,
    password: String,
    client: reqwest::Client,
}

impl PendingDelete {
    async fn send(self) {
        match self
            .client
            .delete(&self.url)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                let outcome = delete_outcome(status, &body);
                if !outcome.is_gone() {
                    tracing::warn!(
                        "scratch class at {} was not deleted on drop: {}",
                        self.url,
                        outcome.why()
                    );
                }
            }
            Err(e) => {
                tracing::warn!("scratch class at {} was not deleted on drop: {e}", self.url)
            }
        }
    }
}

/// #619: a scratch class that outlives one request. Deleted on drop by its guard.
pub(crate) struct ScratchClass {
    doc_name: String,
    guard: ScratchGuard,
}

impl ScratchGuard {
    fn armed(url: String, username: String, password: String, client: reqwest::Client) -> Self {
        Self {
            pending: Some(PendingDelete {
                url,
                username,
                password,
                client,
            }),
        }
    }

    /// The class is gone, so there is nothing left to clean up.
    fn disarm(&mut self) {
        self.pending = None;
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            // Deliberately detached: `Drop` cannot await, and the runtime outlives this future in
            // the timeout case. `drop` on the handle satisfies `must_use` without `let _ =`,
            // which would trip `clippy::let_underscore_future` on a JoinHandle.
            Ok(handle) => drop(handle.spawn(pending.send())),
            Err(_) => {
                // No runtime: the process is on its way out, where a detached task would never be
                // polled. This one brings its own.
                drop(std::thread::spawn(
                    move || match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(rt) => rt.block_on(pending.send()),
                        Err(e) => tracing::warn!("no runtime for the scratch delete: {e}"),
                    },
                ))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnreadableOutput {
    /// `result.content` was absent, or an empty array: the SELECT returned no row at all.
    ///
    /// MEASURED against a live instance's `/api/atelier/v8/<ns>/action/query`: `SELECT 1 AS result
    /// WHERE 1=0` answers **HTTP 200** with
    /// `{"status":{"errors":[],"summary":""},"console":[],"result":{"content":[]}}` — no error, no
    /// row. So this is a real response shape, not a defensive invention.
    NoRow,
    /// A row came back, but with no `result` column in it.
    NoResultColumn,
    /// The `result` column was there and was not a string.
    ///
    /// Not observed from Atelier: a SQL NULL arrives as the empty STRING (measured — `SELECT NULL
    /// AS result` answers `"content": [{"result": ""}]`), which is what lets the string case keep
    /// reading `""` as an empty output. Kept as its own case anyway, because the alternative is to
    /// default it to `""` and that is the reading this enum exists to prevent.
    NotAString,
}

impl UnreadableOutput {
    /// The clause the caller puts in its error, naming the shape that was wrong.
    pub(crate) fn why(self) -> &'static str {
        match self {
            Self::NoRow => "the query returned no row",
            Self::NoResultColumn => "the row carried no 'result' column",
            Self::NotAString => "the 'result' column was not a string",
        }
    }
}

/// What a generated SqlProc's `SELECT <proc>() AS result` reply says about the captured output.
///
/// The two outcomes are indistinguishable in the VALUE and distinct only in the reply's SHAPE,
/// which is why this is an enum and not an `Option<&str>`: `content[0].result` read with
/// `as_str().unwrap_or("")` answers a reply that carried no row with the empty string, and 66 call
/// sites read an empty string as *the script produced no output*. #362 fixed that for the reply
/// shapes that carry an ERROR; this is the shape that carries neither an error nor an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CapturedOutput {
    /// One row, one string `result`: whatever the script wrote, **the empty string included**. A
    /// script that writes nothing is a success with no output, and that case has to survive this
    /// split — it is the one that breaks if the new case over-reaches.
    Wrote(String),
    /// Nothing in the reply can be read as the captured output. NOT an empty output.
    Unreadable(UnreadableOutput),
}

/// Read the captured output out of a successful (`QueryOutcome::Rows`) generator reply.
///
/// The transport decode lives here too — `$C(1)` back to `\n`, the encoding `build_exec_class`
/// applies on the way out — so a reply shape and its decoding cannot drift apart.
pub(crate) fn captured_output(body: &serde_json::Value) -> CapturedOutput {
    let Some(row) = body["result"]["content"]
        .as_array()
        .and_then(|rows| rows.first())
    else {
        return CapturedOutput::Unreadable(UnreadableOutput::NoRow);
    };
    match row.get("result") {
        Some(serde_json::Value::String(s)) => CapturedOutput::Wrote(s.replace('\x01', "\n")),
        Some(_) => CapturedOutput::Unreadable(UnreadableOutput::NotAString),
        None => CapturedOutput::Unreadable(UnreadableOutput::NoResultColumn),
    }
}

/// Whether the connected IRIS instance is a production (Live) system.
/// Detected at probe time via `^%SYS("SystemMode")` SQL query.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum SystemMode {
    Live,        // "LIVE" — lock write tools
    Development, // "DEVELOPMENT" — allow write tools
    Test,        // "TEST" — allow write tools
    /// "FAILOVER": a mirror failover or DR member, not a development system. Locks write tools,
    /// as LIVE does; #622 already refuses a TestProduction on both.
    Failover,
    #[default]
    Unknown, // not set, or a wording IRIS does not document — apply namespace heuristic
    /// The read itself failed (HTTP error, SQL error, no reply). The gate treats it as `Unknown`,
    /// so who may write is unchanged, but it is reported as what it is: a mode nobody read is not
    /// a mode that is unset (#320's accepted residual, now visible in `check_config`).
    Unreadable,
}

/// Which version of the Atelier REST API to use.
#[derive(Debug, Clone, PartialEq)]
pub enum AtelierVersion {
    V8,
    V2,
    V1,
}

impl AtelierVersion {
    /// The `api` level from the Atelier root descriptor, mapped to the URL shape every later request
    /// uses.
    ///
    /// #288: this match existed THREE times — twice in `discovery.rs` and once in
    /// [`IrisConnection::probe`] — and all three have to agree or a connection addresses the wrong
    /// endpoints. Absent, null or unparseable means V1: the oldest shape, and the safe assumption
    /// for a server that did not say.
    pub(crate) fn from_api_level(api: Option<u64>) -> Self {
        match api {
            Some(v) if v >= 8 => Self::V8,
            Some(v) if v >= 2 => Self::V2,
            _ => Self::V1,
        }
    }

    pub fn version_str(&self) -> &'static str {
        match self {
            AtelierVersion::V8 => "v8",
            AtelierVersion::V2 => "v2",
            AtelierVersion::V1 => "v1",
        }
    }
}

/// A resolved connection to a running IRIS instance via Atelier REST API.
/// T011: manual Debug impl redacts `password` (P1/FR-022).
#[derive(Clone)]
pub struct IrisConnection {
    /// Base URL e.g. "http://localhost:52773" or "http://localhost:80/prefix"
    pub base_url: String,
    pub namespace: String,
    pub username: String,
    pub password: String,
    pub version: Option<String>,
    pub atelier_version: AtelierVersion,
    pub source: DiscoverySource,
    pub port_superserver: Option<u16>,
    /// Detected at probe time — controls write-tool availability (issue #26).
    pub system_mode: SystemMode,
    /// Issue #101: the HTTP status the Atelier root probe got, or `None` if the probe never
    /// ran or never got a response. The server already KNEW a wrong password had been
    /// rejected — `probe()` logged it to `tracing::debug!` and threw it away, while
    /// `check_config`, the tool whose own description says to call it to diagnose exactly
    /// this, went on reporting `connected: true`.
    pub probe_status: Option<u16>,
    /// Issue #101: `Some(true)` when the root probe got an HTTP *response* of any status,
    /// `Some(false)` when it ran and the request never completed (closed port, unroutable
    /// host), `None` when the probe never ran. `probe_status` alone cannot express the
    /// middle case — it is `None` for "never ran" AND for "ran, got nothing", and
    /// `check_config` needs those apart to answer `connected` honestly without turning
    /// "never asked" into a claim.
    pub probe_reached: Option<bool>,
    /// #582: `true` when this connection's password is the built-in `SYS`, because nothing gave
    /// one: the discovery steps that read `IRIS_PASSWORD` (env vars, `IRIS_CONTAINER`, the Docker
    /// and localhost scans) fall back to `SYS` when it is unset. `check_config` reports it, so a
    /// connection that works only because the instance happens to use the default, and a 401 on a
    /// file or environment that never named a password, both say so. Set by
    /// [`crate::iris::discovery::discover_iris`]; `false` everywhere else, because the config file,
    /// `--host` and the VS Code reader refuse a missing password instead of defaulting (#584, #189).
    pub password_defaulted: bool,
    /// S5: the source-control mode the connection's own config names (`source_control` in the
    /// file, or in its `[instance.<name>]` block). Outranks IRIS_INTEROP_SCM and `.claude/iis-scm`,
    /// which are one value for the whole process and so cannot tell two instances apart. `None`:
    /// those decide, as before.
    pub scm_override: Option<crate::scm_mode::ScmMode>,
}

/// T011: Manual Debug implementation — never prints the password.
impl fmt::Debug for IrisConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IrisConnection")
            .field("base_url", &self.base_url)
            .field("namespace", &self.namespace)
            .field("username", &self.username)
            .field("password", &"[redacted]")
            .field("version", &self.version)
            .field("atelier_version", &self.atelier_version)
            .field("source", &self.source)
            .field("port_superserver", &self.port_superserver)
            .field("system_mode", &self.system_mode)
            .field("probe_status", &self.probe_status)
            .field("probe_reached", &self.probe_reached)
            .field("scm_override", &self.scm_override)
            .finish()
    }
}

/// Issue #101/#102: what a GET of the Atelier ROOT descriptor actually established.
///
/// See [`IrisConnection::root_probe`]. The `Option<Vec<String>>` this replaces answered
/// "cannot tell" to a question it could in fact answer, and every caller read "cannot tell"
/// as licence to keep its own guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootProbe {
    /// The root descriptor was read: these namespaces are visible to these credentials.
    Namespaces(Vec<String>),
    /// IRIS answered `/api/atelier/` with **404**. Every IRIS with the Atelier REST
    /// application enabled serves that URL, so this is a positive finding, not an absence
    /// of one: the application is not published where this server is looking. The usual
    /// cause is a wrong (or missing) `IRIS_WEB_PREFIX`; the other is the web application
    /// being disabled.
    NoAtelierHere { url: String },
    /// Nothing was established: the request never completed, or IRIS answered with a status
    /// or a body this probe cannot read anything into. Never a claim.
    Unknown,
}

#[derive(Debug, Clone)]
pub enum DiscoverySource {
    LocalhostScan { port: u16 },
    Docker { container_name: String },
    VsCodeSettings,
    EnvVar,
    ExplicitFlag,
}

/// Structured result from a document compile operation.
#[derive(Debug)]
pub struct CompileResult {
    pub errors: Vec<String>,
    pub console: Vec<String>,
}

impl CompileResult {
    pub fn success(&self) -> bool {
        self.errors.is_empty()
    }

    /// IRIS's own `Detected N errors during compilation` count, when the console carried it.
    /// Cross-check it against `errors.len()` before presenting this list as complete —
    /// see [`crate::tools::detected_error_count`].
    pub fn detected_error_count(&self) -> Option<usize> {
        crate::tools::detected_error_count(self.console.iter().map(String::as_str))
    }
}

impl IrisConnection {
    pub fn new(
        base_url: impl Into<String>,
        namespace: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
        source: DiscoverySource,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            namespace: namespace.into(),
            username: username.into(),
            password: password.into(),
            version: None,
            atelier_version: AtelierVersion::V1,
            source,
            port_superserver: None,
            system_mode: SystemMode::Unknown,
            probe_status: None,
            probe_reached: None,
            password_defaulted: false,
            scm_override: None,
        }
    }

    /// The source-control mode for this connection: its own config's, else the process-wide
    /// setting (IRIS_INTEROP_SCM, then `.claude/iis-scm`).
    pub fn scm_mode(&self) -> crate::scm_mode::ScmMode {
        self.scm_override.unwrap_or_else(crate::scm_mode::scm_mode)
    }

    /// Returns true if write-capable tools should be registered.
    /// Checks SystemMode, namespace heuristics, and IRIS_ALLOW_PROD override (issue #26).
    pub fn is_write_allowed(&self) -> bool {
        write_allowed_with(
            read_only_mode(),
            &self.system_mode,
            &self.namespace,
            std::env::var("IRIS_ALLOW_PROD")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
        )
    }

    /// Build the full Atelier REST URL for a given path suffix.
    pub fn atelier_url(&self, path: &str) -> String {
        format!(
            "{}/api/atelier{}",
            self.base_url.trim_end_matches('/'),
            path
        )
    }

    /// Build a versioned Atelier URL using the detected API version and the connection namespace.
    pub fn atelier_url_versioned(&self, path: &str) -> String {
        self.versioned_ns_url(&self.namespace.clone(), path)
    }

    /// Build a versioned Atelier URL for an explicit namespace.
    pub fn versioned_ns_url(&self, namespace: &str, path: &str) -> String {
        let v = self.atelier_version.version_str();
        // URL-encode namespace so %SYS becomes %25SYS in the path component
        let ns_encoded = urlencoding::encode(namespace);
        self.atelier_url(&format!("/{}/{}{}", v, ns_encoded, path))
    }

    /// Probe this connection: fetch IRIS version, Atelier API level, and SystemMode.
    pub async fn probe(&mut self) {
        let store = std::sync::Arc::new(crate::iris::csp_session::CspSessionStore::new());
        let client = match Self::probe_client(store.clone()) {
            Ok(c) => c,
            Err(_) => return,
        };

        let url = self.atelier_url("/");
        let probe = client
            .get(&url)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await;
        // #101: record REACHED separately from the status. A closed port and a probe that
        // never ran both leave `probe_status` at None, and `check_config` must not report
        // them the same way — one is a definite "IRIS did not answer", the other is
        // "nobody asked", and only the first may become `connected: false`.
        self.probe_reached = Some(probe.is_ok());
        if let Ok(resp) = probe {
            let status = resp.status();
            self.probe_status = Some(status.as_u16());
            if status.is_success() {
                if let Ok(body) = resp.json::<serde_json::Value>().await {
                    tracing::debug!("Atelier root response: {}", body);
                    let content = &body["result"]["content"];
                    // NOTE: deliberately NOT `fingerprint_atelier_root`. That helper refuses a
                    // descriptor whose version does not name IRIS, which is right when DECIDING
                    // whether to adopt a connection. `probe` runs against a connection the user
                    // configured explicitly: its job is to record what the server reports, not to
                    // veto it. Only the api mapping is shared (#288).
                    self.version = content["version"].as_str().map(|v| v.to_string());
                    self.atelier_version = AtelierVersion::from_api_level(content["api"].as_u64());
                }
            } else {
                tracing::debug!("Atelier root probe got HTTP {}", status);
            }
        }

        // Detect SystemMode via SQL against %SYS global (issue #26).
        // One extra round-trip at startup; result cached for session lifetime.
        let mode = self.detect_system_mode(&client).await;
        self.system_mode = mode;
        // iris-legacy-kit#14: the probe's session is the server's session from here on.
        self.keep_probe_session(&store, &client).await;
        tracing::info!(
            host = %self.base_url,
            version = ?self.version,
            system_mode = ?self.system_mode,
            write_allowed = self.is_write_allowed(),
            "iris-agentic-dev: connection probed"
        );
    }

    /// Issue #93: the namespaces these credentials can actually reach, read from the
    /// Atelier root descriptor (`result.content.namespaces`) — the same URL `probe()`
    /// already fetches for version/api, so transport, auth and prefix handling are
    /// pre-validated. 439 bytes and ~6 ms on the dev instance.
    ///
    /// An Atelier 404 for a MISSING NAMESPACE comes back with a zero-byte body, which is
    /// byte-for-byte indistinguishable from a 404 for a missing document — so a tool that
    /// wants to tell those apart has to ask a second question. This is that question.
    ///
    /// Fetched fresh at the moment of the question and never cached: a namespace can be
    /// created while this server runs, and a stale "does not exist" is precisely the wrong
    /// answer #93 is about. It only ever runs on a path that has ALREADY failed.
    ///
    /// `None` always means *cannot tell*. Callers must keep their own error in that case and
    /// never turn `None` into a positive claim about a namespace. Callers that need to tell
    /// the two *reasons* for `None` apart — "the Atelier app is not at this URL at all" vs
    /// "the probe established nothing" — use [`IrisConnection::root_probe`] instead.
    ///
    /// The list reflects ACCESSIBILITY, not raw existence: `%Atelier.v1.Utils.General`
    /// filters to what the authenticated user can reach, so a namespace that exists but is
    /// invisible to these credentials is absent from it. Messages built from this must say
    /// so.
    pub async fn accessible_namespaces(&self, client: &reqwest::Client) -> Option<Vec<String>> {
        match self.root_probe(client).await {
            RootProbe::Namespaces(list) => Some(list),
            _ => None,
        }
    }

    /// Issue #101/#102: the same GET as [`IrisConnection::accessible_namespaces`], keeping the
    /// finding it used to throw away.
    ///
    /// `Option<Vec<String>>` collapsed three different outcomes into one `None`, and the
    /// difference between them is the whole answer. A **404 on `/api/atelier/`** is not
    /// "cannot tell": a working Atelier always serves its own root descriptor, so a 404 there
    /// says positively that the REST application is not published at this URL — the signature
    /// of a wrong `IRIS_WEB_PREFIX`. Treating that as "cannot tell" is what let `iris_doc`
    /// mode=head answer `{"success":true,"exists":false}` for a class that provably exists,
    /// and what stripped the `IRIS_WEB_PREFIX` diagnosis off `iris_query`'s bare 404.
    ///
    /// Everything else — transport failure, 5xx, 401/403, or a 2xx body with no `namespaces`
    /// array (an older or foreign server) — stays [`RootProbe::Unknown`]. Those are genuinely
    /// unknowable and must never become a claim.
    pub async fn root_probe(&self, client: &reqwest::Client) -> RootProbe {
        let url = self.atelier_url("/");
        let resp = match client
            .get(&url)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!("Atelier root probe did not complete: {e}");
                return RootProbe::Unknown;
            }
        };
        let status = resp.status();
        if status.as_u16() == 404 {
            tracing::debug!("Atelier root descriptor 404 at {url} — no Atelier application here");
            return RootProbe::NoAtelierHere { url };
        }
        if !status.is_success() {
            tracing::debug!("Atelier root namespace probe got HTTP {status}");
            return RootProbe::Unknown;
        }
        let Ok(body) = resp.json::<serde_json::Value>().await else {
            return RootProbe::Unknown;
        };
        match body["result"]["content"]["namespaces"].as_array() {
            Some(arr) => RootProbe::Namespaces(
                arr.iter()
                    .filter_map(|n| n.as_str().map(str::to_string))
                    .collect(),
            ),
            None => RootProbe::Unknown,
        }
    }

    /// Query `^%SYS("SystemMode")` to detect whether this is a Live instance.
    async fn detect_system_mode(&self, client: &reqwest::Client) -> SystemMode {
        let url = self.versioned_ns_url("%SYS", "/action/query");
        let resp = client
            .post(&url)
            .basic_auth(&self.username, Some(&self.password))
            .json(&serde_json::json!({
                "query": "SELECT Value FROM %Library.Global_Get('%SYS', '^%SYS(\"SystemMode\")')"
            }))
            .send()
            .await;
        let (status, body) = match resp {
            Ok(r) => {
                let status = r.status().as_u16();
                (status, r.json::<serde_json::Value>().await.ok())
            }
            Err(e) => {
                tracing::warn!("SystemMode could not be read: {e}");
                return SystemMode::Unreadable;
            }
        };
        system_mode_from_reply(status, body.as_ref())
    }

    /// Execute ObjectScript code via the write-compile-query cycle (pure HTTP, no docker).
    /// FR-023: retries up to 3 times with 100/200/400ms backoff on network errors or HTTP 5xx.
    pub async fn execute_via_generator(
        &self,
        code: &str,
        namespace: &str,
        client: &reqwest::Client,
    ) -> anyhow::Result<String> {
        self.execute_via_generator_for(code, namespace, client, None)
            .await
    }

    /// [`Self::execute_via_generator`] for a caller that has a `timeout` of its own (#576).
    ///
    /// `run_timeout` is the time the request that RUNS the code may wait for its reply. `None`
    /// keeps the client's 30 s default, which is shorter than any suite or long script a caller
    /// is entitled to ask for: the caller's `timeout: 600` used to stop at the client, never
    /// reaching the transport.
    ///
    /// Only the steps BEFORE the code runs (PUT, compile) are retried. Once the SqlProc call has
    /// been sent the code may have started, so a failure there is a [`RunMayStillBeGoing`] and is
    /// returned as it is.
    pub async fn execute_via_generator_for(
        &self,
        code: &str,
        namespace: &str,
        client: &reqwest::Client,
        run_timeout: Option<std::time::Duration>,
    ) -> anyhow::Result<String> {
        self.generator_with_retry(code, namespace, client, run_timeout, RunKind::UserCode)
            .await
    }

    /// [`Self::execute_via_generator`] for a caller whose code only READS (#599).
    ///
    /// The difference is what happens when the connection breaks after the run request was sent.
    /// For user code that is a [`RunMayStillBeGoing`] and is never repeated (#576). A read changes
    /// nothing, so the same bounded retry the PUT and compile steps get applies to it too, and its
    /// final error says so instead of saying the code may still be running. A read that runs out of
    /// time is still not repeated.
    ///
    /// Declaring a caller read-only is a claim about the code it sends: use it only where that code
    /// changes nothing in IRIS and runs no code the user or a provider wrote.
    pub async fn execute_via_generator_read_only(
        &self,
        code: &str,
        namespace: &str,
        client: &reqwest::Client,
    ) -> anyhow::Result<String> {
        self.generator_with_retry(code, namespace, client, None, RunKind::ReadOnly)
            .await
    }

    async fn generator_with_retry(
        &self,
        code: &str,
        namespace: &str,
        client: &reqwest::Client,
        run_timeout: Option<std::time::Duration>,
        kind: RunKind,
    ) -> anyhow::Result<String> {
        let delays = [
            std::time::Duration::from_millis(100),
            std::time::Duration::from_millis(200),
            std::time::Duration::from_millis(400),
        ];
        let mut last_err = anyhow::anyhow!("no attempts made");

        for (attempt, delay) in delays.iter().enumerate() {
            match self
                .execute_via_generator_once(code, namespace, client, run_timeout, kind)
                .await
            {
                Ok(output) => {
                    if attempt > 0 {
                        tracing::info!(
                            "execute_via_generator succeeded on attempt {}",
                            attempt + 1
                        );
                    }
                    return Ok(output);
                }
                Err(e) => {
                    let msg = e.to_string();
                    if !retryable_attempt(&e) || attempt == delays.len() - 1 {
                        return Err(e);
                    }
                    // Transient on cold-start (private web server still warming up) — debug only;
                    // the success path logs at info so a recovery is still visible.
                    tracing::debug!(
                        "execute_via_generator attempt {} failed ({}), retrying in {:?}",
                        attempt + 1,
                        msg,
                        delay
                    );
                    last_err = e;
                    tokio::time::sleep(*delay).await;
                }
            }
        }
        Err(last_err)
    }

    /// Single attempt of execute_via_generator (no retry logic).
    async fn execute_via_generator_once(
        &self,
        code: &str,
        namespace: &str,
        client: &reqwest::Client,
        run_timeout: Option<std::time::Duration>,
        kind: RunKind,
    ) -> anyhow::Result<String> {
        let id: String = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(12)
            .collect();
        // Dedicated scratch package `IrisDevTmp` — NOT `User.*`. The temp executor class must not
        // land in the User package, where real application data lives (e.g. the `User.PatientData`
        // seed in the workshop): a leaked temp class there pollutes a real namespace and can be
        // mistaken for / collide with application classes. `IrisDevTmp` is obviously-disposable and
        // never in use. The package name IS the SQL schema (the `User`->`SQLUser` special-case does
        // not apply), so the SqlProc is `IrisDevTmp.Run<id>_Execute`. This also covers iris_test,
        // which runs through the same generator.
        let class_name = format!("IrisDevTmp.Run{}", id);
        let doc_name = format!("{}.cls", class_name);
        // "output" is a reserved word in IRIS SQL — Execute() aliases its column as "result".
        let sql_func = format!("IrisDevTmp.Run{}_Execute", id);
        let content = Self::build_exec_class(&class_name, code);

        // 1. PUT the class document
        let put_url = self.versioned_ns_url(
            namespace,
            &format!("/doc/{}", urlencoding::encode(&doc_name)),
        );
        let put_resp = client
            .put(&put_url)
            .basic_auth(&self.username, Some(&self.password))
            .json(&serde_json::json!({"enc": false, "content": content}))
            .send()
            .await?;
        if !put_resp.status().is_success() {
            // #101/#102: typed, with the SAME text it has always emitted — the caller can now
            // ask whether the 404 is a missing NAMESPACE rather than reporting Docker.
            let status = put_resp.status();
            return Err(anyhow::Error::new(AtelierHttpError::new(
                status,
                put_url,
                "",
                format!("PUT doc failed: HTTP {}", status),
            )));
        }

        // #465: from here the class EXISTS in the namespace, so every exit from this function
        // owes it a DELETE — including the exits that are not returns. A timeout at any of the
        // four `tokio::time::timeout` call sites in tools/mod.rs drops this future where it
        // stands, and the three `?` returns below (the compile send, the query send and the body
        // read) leave by a path that cannot run cleanup code. The guard covers all four without
        // any of them changing.
        let mut scratch = ScratchGuard::armed(
            put_url,
            self.username.clone(),
            self.password.clone(),
            client.clone(),
        );

        // 2. Compile
        let compile_url = self.versioned_ns_url(namespace, "/action/compile?flags=cuk");
        let compile_resp = client
            .post(&compile_url)
            .basic_auth(&self.username, Some(&self.password))
            .json(&serde_json::json!([doc_name]))
            .send()
            .await?;
        if !compile_resp.status().is_success() {
            let status = compile_resp.status();
            self.delete_scratch(&mut scratch, &doc_name, namespace, client)
                .await;
            return Err(anyhow::Error::new(AtelierHttpError::new(
                status,
                compile_url,
                "",
                format!("compile HTTP {}", status),
            )));
        }
        let compile_body: serde_json::Value = compile_resp.json().await.unwrap_or_default();
        // #391: the compile verdict is RECORDED here and surfaced at step 3. It deliberately has no
        // control flow of its own.
        //
        // Two separate defects met in the block this replaces. It decided "did the scratch class
        // compile?" from `result.log` ALONE — the only reader of that key in the workspace, against
        // nine sites that consult `status.errors` — so the whole class of failure IRIS reports only
        // there was invisible: one stray brace gives `ERROR #5559: ... non-matching {} or ()
        // characters ...` in `status.errors` with an EMPTY log, which read as a clean compile. And
        // it bailed, which the issue's author implemented and then MEASURED regressing the commoner
        // input: with `flags=cuk` a class can carry a reported compile error and still expose a
        // callable `Execute()`, so `Set x=` went from a good answer (IRIS_RUNTIME_ERROR, <SYNTAX>,
        // `source_line`) to a bare failure.
        //
        // A compile diagnosis is therefore a HYPOTHESIS. Whether `Execute()` runs is the
        // authoritative test, and it is one round trip away. `compile_error_list` is the shared
        // reader the other sites use - `status.errors`, `result.log` and the console in one union -
        // so this site cannot fall a source behind again.
        let compile_console: Vec<String> = compile_body["console"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let compile_diagnosis = crate::tools::compile_error_list(&compile_body, &compile_console);

        // 3. Query via SQL
        // "output" is a reserved word in IRIS SQL — use "result" as the column alias.
        let sql = format!("SELECT {}() AS result", sql_func);
        let query_url = self.versioned_ns_url(namespace, "/action/query");
        // #576: this is the request that RUNS the code, and it is the only one that gets the
        // caller's timeout. From here a transport failure cannot tell "never started" from
        // "started, reply lost", so it is typed and never retried or re-sent.
        let mut query_req = client
            .post(&query_url)
            .basic_auth(&self.username, Some(&self.password))
            .json(&serde_json::json!({"query": sql}));
        if let Some(t) = run_timeout {
            query_req = query_req.timeout(t);
        }
        let query_resp = match query_req.send().await {
            Ok(r) => r,
            Err(e) => return Err(run_request_error(e, run_timeout, kind)),
        };
        // #362: this was `query_resp.json().await.unwrap_or_default()` indexed into
        // `result.content[0].result` with `unwrap_or("")`. A SqlProc that fails at RUNTIME answers
        // HTTP 200 with the diagnosis in `status.errors` and no `content` key at all, so that chain
        // produced `Ok("")` — and 66 call sites read an empty string as "the script produced no
        // output" while the error text was discarded. Measured: a captured output of 3,600,000 chars
        // returns fine and 3,700,000 fails with <MAXSTRING>, so the tool was correct right up to
        // IRIS's limit and then reported *nothing found* for the one large document.
        //
        // The three cases are distinct in the RESPONSE, not in the value — `status.errors` empty
        // with `content` present vs `status.errors` populated with `result: {}` — and
        // `interpret_query_response` already draws exactly that line. The generator was the one
        // request path in this file that never used it (#105's duplication, missing the error half
        // rather than the retry).
        let query_status = query_resp.status();
        let query_text = match query_resp.text().await {
            Ok(t) => t,
            Err(e) => return Err(run_request_error(e, run_timeout, kind)),
        };
        let output = match interpret_query_response(query_status, &query_text) {
            // A successful SELECT with an empty value IS a script that wrote nothing — but a
            // successful SELECT that returned NO ROW is not, and `as_str().unwrap_or("")` gave
            // both of them the empty string. `captured_output` draws that line; this arm no
            // longer defaults anything.
            QueryOutcome::Rows(body) => match captured_output(&body) {
                CapturedOutput::Wrote(output) => output,
                CapturedOutput::Unreadable(kind) => {
                    // Every other arm here returns early and so has to delete the scratch class
                    // itself; this one now does too, or an unreadable reply leaks an
                    // `IrisDevTmp.Run*` class into the namespace.
                    self.delete_scratch(&mut scratch, &doc_name, namespace, client)
                        .await;
                    // Deliberately NOT an `IrisReportedError`. That type means IRIS executed the
                    // code and reported a verdict about it, which makes a second transport neither
                    // a remedy nor a second opinion. Here IRIS reported nothing at all: the code
                    // may have run and the reply may still have come back shaped like this, so
                    // whether it ran is exactly what cannot be concluded — and an untyped error
                    // leaves the docker leg available as the second opinion it genuinely is.
                    //
                    // The body is included because its shape IS the finding, and it is the only
                    // thing that distinguishes this from the cases #362 already separated.
                    if compile_diagnosis.is_empty() {
                        anyhow::bail!(
                            "the generated SqlProc answered HTTP 200 and reported no error, but \
                             {}, so nothing can be concluded about the code's output — this is \
                             NOT an empty result from IRIS. Reply was: {}",
                            kind.why(),
                            truncate_body(&body.to_string(), 300)
                        );
                    }
                    // #391: a recorded compile diagnosis is the CAUSE, and leads here as it does
                    // in the arms either side of this one.
                    anyhow::bail!(
                        "the scratch class did not compile: {}; the SqlProc call then answered \
                         HTTP 200 and reported no error, but {}, so nothing can be concluded \
                         about the code's output. Reply was: {}",
                        compile_diagnosis.join("; "),
                        kind.why(),
                        truncate_body(&body.to_string(), 300)
                    );
                }
            },
            QueryOutcome::IrisError(msg) => {
                self.delete_scratch(&mut scratch, &doc_name, namespace, client)
                    .await;
                // #391: `Execute()` did not run, so the recorded compile diagnosis is now the
                // CAUSE and the SqlProc failure is its consequence. Tri-state rather than an
                // unconditional prefix: with nothing recorded this is byte-for-byte the message
                // it has always emitted.
                //
                // #390: typed. IRIS answered 200 and reported this itself, which is a verdict
                // about the code - the docker-exec fallback is neither a remedy nor a second
                // opinion for it.
                let text = if compile_diagnosis.is_empty() {
                    format!("the generated SqlProc failed: {msg}")
                } else {
                    format!(
                        "the scratch class did not compile: {}; the SqlProc call then failed: {msg}",
                        compile_diagnosis.join("; ")
                    )
                };
                return Err(anyhow::Error::new(IrisReportedError { text }));
            }
            QueryOutcome::HttpError { status, snippet } => {
                self.delete_scratch(&mut scratch, &doc_name, namespace, client)
                    .await;
                return Err(anyhow::Error::new(AtelierHttpError::new(
                    status,
                    query_url,
                    snippet,
                    format!("query HTTP {status}"),
                )));
            }
            QueryOutcome::NonJson { status, snippet } => {
                self.delete_scratch(&mut scratch, &doc_name, namespace, client)
                    .await;
                // #391: the recorded diagnosis leads here too - it is still the best account of
                // why nothing usable came back. #390: deliberately NOT typed, though. A 200 whose
                // body is not JSON is a proxy page or a login redirect, i.e. a TRANSPORT fault,
                // and for that the docker leg genuinely is a second opinion.
                if compile_diagnosis.is_empty() {
                    anyhow::bail!("non-JSON response from {query_url} (HTTP {status}): {snippet}");
                }
                anyhow::bail!(
                    "the scratch class did not compile: {}; the query then returned a non-JSON \
                     response from {query_url} (HTTP {status}): {snippet}",
                    compile_diagnosis.join("; ")
                );
            }
        };

        // 4. Delete the temp class (best-effort)
        self.delete_scratch(&mut scratch, &doc_name, namespace, client)
            .await;

        Ok(output)
    }

    /// Build the `.cls` source lines for the temp executor class.
    ///
    /// Two-method design (replaces the old `CodeMode = objectgenerator` trap that silently
    /// returned `output:"" success:true`): the user code lives in `RunUser()` and runs at
    /// CALL time. A bare top-level `Quit`/`Return` in user code now only returns from
    /// `RunUser` — it can no longer abort the generator before the method body is emitted.
    /// `Execute()` (the SqlProc) redirects the device to a temp file, calls `RunUser()`,
    /// restores the device, and returns the captured output (newlines encoded as `$C(1)`
    /// for the existing Rust-side transport decode in `execute_via_generator_once`).
    fn build_exec_class(class_name: &str, code: &str) -> Vec<String> {
        let mut lines: Vec<String> = vec![
            // $$$macros in USER code ($$$OK, $$$ISERR, $$$ThrowOnError...) must resolve
            // regardless of whether this IRIS version implicitly includes %occInclude
            // for class compiles (issue #22, upstream 713c23c).
            "Include %occInclude".into(),
            "".into(),
            format!("Class {} [ Final ]", class_name),
            "{".into(),
            "".into(),
            "/// Holds the user-supplied code; runs at call time. A Quit/Return here only".into(),
            "/// returns from RunUser, so Execute still captures whatever was written.".into(),
            "ClassMethod RunUser()".into(),
            "{".into(),
        ];
        for line in code.lines() {
            lines.push(format!("  {}", line));
        }
        lines.extend([
            "}".into(),
            "".into(),
            "ClassMethod Execute() As %String [ SqlProc ]".into(),
            "{".into(),
            // Portable temp path resolved on the IRIS SERVER (not the client): %Library.File.TempFilename
            // returns a path in the instance's mgr/Temp dir, correct on Windows AND Linux. The old
            // hardcoded "/tmp/irisd_<id>.txt" only existed on Linux, so the Open below failed on a
            // native Windows IRIS ($TEST=0 -> "output capture unavailable"). See upstream issue #56.
            "  Set tmpfile = ##class(%Library.File).TempFilename(\"txt\")".into(),
            "  Set savedIO = $IO".into(),
            // #464: `/IOT="UTF8"` on the WRITE end. Without it IRIS translates the device
            // through the process default, which is an 8-bit table on a Unicode instance, so
            // every code point above 255 written by the body arrives as `?`. Measured on
            // 2026.1 before the fix: hiragana -> "?????", kanji -> "???", the euro sign -> "?",
            // an emoji surrogate pair -> "??". Latin-1 accents survived, which is why this
            // went unnoticed — Spanish text looks fine and CJK does not.
            "  Open tmpfile:(\"WNS\":/IOT=\"UTF8\"):5".into(),
            "  If '$TEST { Quit \"ERROR: output capture unavailable\" }".into(),
            "  Use tmpfile".into(),
            // #437: record which device is current when the body is done, so a body that
            // moved it can be reported instead of silently losing its output. Initialised to
            // `tmpfile` so the check cannot fire on a path that never reached a snapshot —
            // that makes "no false positive" independent of the control flow below, and the
            // live test is what proves the check can still FIRE.
            "  Set devio = tmpfile".into(),
            "  Try {".into(),
            "    Do ..RunUser()".into(),
            // Snapshotted on BOTH arms, before anything else writes: the Catch's own
            // `Write` would otherwise go to the moved device and be lost with the rest.
            "    Set devio = $IO".into(),
            "  } Catch ex {".into(),
            "    Set devio = $IO".into(),
            "    Use tmpfile".into(),
            "    Write \"ERROR: \",ex.DisplayString(),!".into(),
            "  }".into(),
            // Re-attach before the sentinel for the same reason, which also restores IDEV-3's
            // invariant (the file ends with a newline) for a body that moved the device.
            "  Use tmpfile".into(),
            "  Write !".into(), // IDEV-3: sentinel ensures temp file always ends with \n
            // Snapshot $ZERROR now, before Close/Use/stream operations below can clobber
            // it. This captures non-exception errors (e.g. an OPEN failure that sets
            // $ZERROR without throwing) so we can surface them if the body produced no
            // output — but WITHOUT writing to tmpfile yet (see the out="" test below).
            "  Set ze = $ZError".into(),
            "  Close tmpfile".into(),
            "  Use savedIO".into(),
            // Read the temp file contents using %Stream for reliability.
            // Read line:0 (timeout 0) fails on some IRIS versions — %Stream.ReadLine is portable.
            "  Set out = \"\"".into(),
            "  Set stream = ##class(%Stream.FileCharacter).%New()".into(),
            // #464: the READ end, and it must be set BEFORE LinkToFile — the stream fixes its
            // translation when it is linked. Both ends are needed: `/IOT` alone writes UTF-8
            // that this read would then decode through the 8-bit default.
            "  Set stream.TranslateTable = \"UTF8\"".into(),
            "  Set sc = stream.LinkToFile(tmpfile)".into(),
            // $SYSTEM.Status.IsOK avoids needing %occStatus.inc in a non-objectgenerator method.
            "  If $SYSTEM.Status.IsOK(sc) {".into(),
            "    While 'stream.AtEnd { Set out = out _ stream.ReadLine() _ $Char(10) }".into(),
            "  }".into(),
            "  Do ##class(%Library.File).Delete(tmpfile)".into(),
            // Only surface a non-exception $ZERROR when the body produced NO output.
            // A residual like <ENDOFFILE> is often left as a benign side effect of an
            // SCM provider's internal Read even when the operation fully succeeded;
            // appending it to a non-empty result corrupted otherwise-valid output.
            "  If (out=\"\") && (ze'=\"\") && (ze'=\",\") { Set out = \"ERROR($ZERROR): \"_ze_$Char(10) }"
                .into(),
            // #437: the body left the current device somewhere else, so everything it wrote
            // after the switch went to that device and is gone. PREPENDED, not appended: the
            // wrapper's abort line has to stay the LAST line for `runtime_abort_line` to find
            // it, and a body that moved the device and then threw produces both.
            //
            // Compared case-insensitively because a native Windows IRIS lower-cases `$IO`
            // (upstream issue 139). Measured on 2026.1/Linux the two are byte-equal — `$IO`
            // inside the capture reads back as the exact `TempFilename` path, and `$IO` after
            // `Use other` equals `other` exactly — so this costs nothing where it is not needed.
            "  If $ZConvert(devio,\"L\")'=$ZConvert(tmpfile,\"L\") { Set out = \"ERROR($DEVICE): output capture lost - the code left the current device on \"_devio_\" instead of the capture file, so anything written after the switch was discarded\"_$Char(10)_out }"
                .into(),
            // Encode newlines as $C(1) for the Rust-side transport (decoded \x01 -> \n).
            "  Quit $Replace(out,$Char(10),$Char(1))".into(),
            "}".into(),
            "".into(),
            "}".into(),
        ]);
        lines
    }

    /// Delete an Atelier document and report what happened.
    ///
    /// #465: this was "best-effort", which in practice meant it sent the DELETE and returned
    /// `Ok(())` without reading the reply — so a refusal was indistinguishable from a clean-up.
    /// A transport failure is still an `Err`; a reply that ARRIVED is `Ok(outcome)` whatever it
    /// says, because the caller's choice is not "did the request go out" but "is the class gone".
    async fn delete_doc(
        &self,
        doc_name: &str,
        namespace: &str,
        client: &reqwest::Client,
    ) -> anyhow::Result<DeleteOutcome> {
        let url = self.versioned_ns_url(
            namespace,
            &format!("/doc/{}", urlencoding::encode(doc_name)),
        );
        let resp = client
            .delete(&url)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        Ok(delete_outcome(status, &body))
    }

    /// Delete the scratch class, and disarm `guard` only if it is really gone.
    ///
    /// A refusal deliberately leaves the guard armed: `Drop` then makes exactly one more attempt
    /// from a fresh task. The alternative is leaving a compiled class in a user's namespace on the
    /// strength of a reply nobody read.
    async fn delete_scratch(
        &self,
        guard: &mut ScratchGuard,
        doc_name: &str,
        namespace: &str,
        client: &reqwest::Client,
    ) {
        match self.delete_doc(doc_name, namespace, client).await {
            Ok(outcome) if outcome.is_gone() => guard.disarm(),
            Ok(outcome) => {
                tracing::warn!("scratch class {doc_name} not deleted: {}", outcome.why())
            }
            Err(e) => tracing::warn!("scratch class {doc_name} delete failed in transport: {e}"),
        }
    }

    /// #619: PUT and compile a scratch class that must outlive one request — `iris_test`'s job
    /// class, which runs in the background while the server polls it. The returned
    /// [`ScratchClass`] deletes the class when it is dropped, so a run whose task ends early still
    /// leaves nothing behind; [`Self::drop_scratch_class`] deletes it and reads the reply.
    pub(crate) async fn put_scratch_class(
        &self,
        class_name: &str,
        source: &str,
        namespace: &str,
        client: &reqwest::Client,
    ) -> anyhow::Result<ScratchClass> {
        let doc_name = format!("{class_name}.cls");
        let put_url = self.versioned_ns_url(
            namespace,
            &format!("/doc/{}", urlencoding::encode(&doc_name)),
        );
        let lines: Vec<&str> = source.lines().collect();
        let put_resp = client
            .put(&put_url)
            .basic_auth(&self.username, Some(&self.password))
            .json(&serde_json::json!({"enc": false, "content": lines}))
            .send()
            .await?;
        let status = put_resp.status();
        if !status.is_success() {
            // Same typed error as the generator's PUT, so a 404 can still be told apart as a
            // missing NAMESPACE by the caller.
            return Err(anyhow::Error::new(AtelierHttpError::new(
                status,
                put_url,
                "",
                format!("PUT doc failed: HTTP {}", status),
            )));
        }
        let mut class = ScratchClass {
            doc_name: doc_name.clone(),
            guard: ScratchGuard::armed(
                put_url,
                self.username.clone(),
                self.password.clone(),
                client.clone(),
            ),
        };
        // A refused document answers 2xx with the refusal in `status.errors` only.
        let put_body: serde_json::Value = put_resp.json().await.unwrap_or_default();
        if let Some(errs) = put_body["status"]["errors"]
            .as_array()
            .filter(|a| !a.is_empty())
        {
            self.delete_scratch(&mut class.guard, &doc_name, namespace, client)
                .await;
            anyhow::bail!("IRIS refused the scratch class {doc_name}: {errs:?}");
        }
        let compile_url = self.versioned_ns_url(namespace, "/action/compile?flags=cuk");
        let compile_resp = client
            .post(&compile_url)
            .basic_auth(&self.username, Some(&self.password))
            .json(&serde_json::json!([doc_name]))
            .send()
            .await?;
        let status = compile_resp.status();
        if !status.is_success() {
            self.delete_scratch(&mut class.guard, &doc_name, namespace, client)
                .await;
            return Err(anyhow::Error::new(AtelierHttpError::new(
                status,
                compile_url,
                "",
                format!("compile HTTP {}", status),
            )));
        }
        let body: serde_json::Value = compile_resp.json().await.unwrap_or_default();
        let console: Vec<String> = body["console"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let errors = crate::tools::compile_error_list(&body, &console);
        if !errors.is_empty() {
            self.delete_scratch(&mut class.guard, &doc_name, namespace, client)
                .await;
            anyhow::bail!(
                "the scratch class {doc_name} did not compile: {}",
                errors.join("; ")
            );
        }
        Ok(class)
    }

    /// #619: call one of a scratch class's SqlProcs ONCE, with a bound on the wait. Never retried,
    /// unlike [`Self::query`]: `Start` and `Stop` change state in IRIS, so a second attempt is a
    /// second action. A transport failure is a [`RunMayStillBeGoing`] — the call may have run.
    pub(crate) async fn call_proc_once(
        &self,
        sql: &str,
        namespace: &str,
        client: &reqwest::Client,
        timeout: std::time::Duration,
    ) -> anyhow::Result<String> {
        let url = self.versioned_ns_url(namespace, "/action/query");
        let resp = match client
            .post(&url)
            .basic_auth(&self.username, Some(&self.password))
            .json(&serde_json::json!({"query": sql}))
            .timeout(timeout)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return Err(run_may_still_be_going_error(e, Some(timeout))),
        };
        let status = resp.status();
        let text = match resp.text().await {
            Ok(t) => t,
            Err(e) => return Err(run_may_still_be_going_error(e, Some(timeout))),
        };
        match interpret_query_response(status, &text) {
            QueryOutcome::Rows(body) => match captured_output(&body) {
                CapturedOutput::Wrote(s) => Ok(s),
                CapturedOutput::Unreadable(kind) => anyhow::bail!(
                    "{sql} answered HTTP 200 and reported no error, but {}: {}",
                    kind.why(),
                    truncate_body(&body.to_string(), 300)
                ),
            },
            QueryOutcome::IrisError(msg) => Err(anyhow::Error::new(IrisReportedError {
                text: format!("{sql} failed: {msg}"),
            })),
            QueryOutcome::HttpError { status, snippet } => Err(anyhow::Error::new(
                AtelierHttpError::new(status, url, snippet, format!("query HTTP {status}")),
            )),
            QueryOutcome::NonJson { status, snippet } => {
                anyhow::bail!("non-JSON response from {url} (HTTP {status}): {snippet}")
            }
        }
    }

    /// Delete a [`ScratchClass`] and read the reply. If the DELETE is refused or lost, the guard
    /// stays armed and logs it when it drops (#465).
    pub(crate) async fn drop_scratch_class(
        &self,
        mut class: ScratchClass,
        namespace: &str,
        client: &reqwest::Client,
    ) {
        let doc_name = class.doc_name.clone();
        self.delete_scratch(&mut class.guard, &doc_name, namespace, client)
            .await;
    }

    /// Execute ObjectScript code via docker exec (iris session stdin).
    ///
    /// LIMITATION: IRIS terminal sessions wrap stdin at ~80 columns when code is
    /// sent as a single line. For code longer than ~80 characters, callers with
    /// an HTTP client should use execute_via_generator() instead — it compiles
    /// user code into a temp class with no line-length restriction.
    ///
    /// This method is preserved for environments without Atelier REST access.
    /// Reads IRIS_CONTAINER fresh on each call to pick up late env var changes.
    pub async fn execute(&self, code: &str, namespace: &str) -> anyhow::Result<String> {
        self.execute_for(code, namespace, std::time::Duration::from_secs(30))
            .await
    }

    /// [`Self::execute`] with the caller's wait (#576). A timeout is a [`RunMayStillBeGoing`]:
    /// the `docker exec` child is not killed, so the session may still be running the code, and
    /// falling through to the HTTP leg would start it a second time.
    pub async fn execute_for(
        &self,
        code: &str,
        namespace: &str,
        wait: std::time::Duration,
    ) -> anyhow::Result<String> {
        let container =
            std::env::var("IRIS_CONTAINER").map_err(|_| anyhow::anyhow!("DOCKER_REQUIRED"))?;
        // I-3: a terminal that asked for a user name once asks every time, after the same wait
        // (13 s per call measured on IRIS 2018.1.2): later calls fail at once.
        if let Some(why) = DOCKER_LOGIN_REFUSED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&container)
        {
            anyhow::bail!("{why}");
        }

        use tokio::io::AsyncWriteExt;

        let mut child = tokio::process::Command::new("docker")
            .args([
                "exec", "-i", &container, "iris", "session", "IRIS", "-U", namespace,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| anyhow::anyhow!("docker not available: {e}"))?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(code.as_bytes()).await;
            let _ = stdin.write_all(b"\nhalt\n").await;
        }

        let output = tokio::time::timeout(wait, child.wait_with_output())
            .await
            .map_err(|_| {
                anyhow::Error::new(RunMayStillBeGoing {
                    text: format!(
                        "docker exec gave no reply within {}s, so the code may still be running",
                        wait.as_secs()
                    ),
                })
            })??;

        let raw = String::from_utf8_lossy(&output.stdout).to_string();
        let stripped = strip_iris_banner(&raw);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if let Some(why) = docker_exec_failure(output.status.code(), &stripped, &stderr) {
            anyhow::bail!("{why}");
        }
        if let Some(why) = docker_login_refused(&raw) {
            DOCKER_LOGIN_REFUSED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(container.clone(), why.clone());
            anyhow::bail!("{why}");
        }
        Ok(stripped)
    }

    /// FR-004: Run a SQL query via the Atelier query endpoint.
    /// Takes an explicit `namespace` parameter rather than always using `self.namespace`.
    /// SELECT via Atelier `/action/query`, with transparent retry on transient transport drops.
    /// SELECTs are idempotent, so retrying is safe. This is what makes long-running iris_test
    /// result reads survive a dropped connection ("error sending request for url .../action/query")
    /// instead of failing the whole run (issue #7). Atelier-level SQL errors (status.errors) are
    /// NOT retried — those are deterministic and bubble up on the first attempt.
    pub async fn query(
        &self,
        sql: &str,
        params: Vec<serde_json::Value>,
        namespace: &str,
        client: &reqwest::Client,
    ) -> anyhow::Result<serde_json::Value> {
        let url = self.versioned_ns_url(namespace, "/action/query");
        match self.query_outcome(sql, params, namespace, client).await? {
            QueryOutcome::Rows(body) => Ok(body),
            QueryOutcome::IrisError(msg) => anyhow::bail!("{}", msg),
            QueryOutcome::HttpError { status, snippet } => {
                let message = if snippet.is_empty() {
                    format!("HTTP {status} from {url}")
                } else {
                    format!("HTTP {status} from {url}: {snippet}")
                };
                Err(anyhow::Error::new(AtelierHttpError::new(
                    status, &url, snippet, message,
                )))
            }
            QueryOutcome::NonJson { snippet, .. } => {
                anyhow::bail!("non-JSON response from {url}: {snippet}")
            }
        }
    }

    /// One `/action/query` request with transparent retry on transient failures, returning
    /// the typed outcome so each caller can render its own envelope.
    ///
    /// SELECTs are idempotent, so retrying is safe. This is what makes long-running
    /// iris_test result reads survive a dropped connection ("error sending request for url
    /// .../action/query") instead of failing the whole run (issue #7). Atelier-level SQL
    /// errors are NOT retried — those are deterministic and return on the first attempt.
    ///
    /// #105: the `iris_query` TOOL used to have its own copy of this request and therefore
    /// none of this retry. The campaign logs show what that cost: one OpenCode run took
    /// four consecutive `IRIS_UNREACHABLE`s from `iris_query` over ~190 s of a transient
    /// sandbox blip, while `check_config` answered fine in between and every
    /// `query`-backed tool rode it out. One request path, one retry policy, two renderers.
    pub(crate) async fn query_outcome(
        &self,
        sql: &str,
        params: Vec<serde_json::Value>,
        namespace: &str,
        client: &reqwest::Client,
    ) -> anyhow::Result<QueryOutcome> {
        let url = self.versioned_ns_url(namespace, "/action/query");
        let delays = [
            std::time::Duration::from_millis(150),
            std::time::Duration::from_millis(350),
            std::time::Duration::from_millis(700),
        ];
        let last = delays.len() - 1;
        let mut last_err: Option<anyhow::Error> = None;
        for (attempt, delay) in delays.iter().enumerate() {
            // A transport failure and a 5xx are the only retryable outcomes. #102: the 5xx
            // arm is STRUCTURAL — it used to depend on the Display text happening to contain
            // "HTTP 5", which a `resp.json()` decode error never did, so a 5xx was never
            // actually retried despite the doc comment promising it.
            let attempt_result = async {
                let resp = client
                    .post(&url)
                    .basic_auth(&self.username, Some(&self.password))
                    .json(&serde_json::json!({"query": sql, "parameters": params.clone()}))
                    .send()
                    .await?;
                let status = resp.status();
                let text = resp.text().await?;
                Ok::<_, reqwest::Error>(interpret_query_response(status, &text))
            }
            .await;

            let retryable = match &attempt_result {
                Err(_) => true,
                Ok(QueryOutcome::HttpError { status, .. }) => status.as_u16() >= 500,
                Ok(_) => false,
            };
            if !retryable || attempt == last {
                return attempt_result.map_err(anyhow::Error::from);
            }
            tracing::debug!(
                "query attempt {} to {url} was retryable, retrying in {:?}",
                attempt + 1,
                delay
            );
            last_err = attempt_result.err().map(anyhow::Error::from);
            tokio::time::sleep(*delay).await;
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no attempts made")))
    }

    /// Compile a document via POST /action/compile. Returns structured errors and console output.
    /// Used by both the CLI `compile` command and the MCP `iris_compile` tool.
    pub async fn compile_document(
        &self,
        doc_name: &str,
        namespace: &str,
        flags: &str,
        client: &reqwest::Client,
    ) -> anyhow::Result<CompileResult> {
        self.compile_documents(std::slice::from_ref(&doc_name), namespace, flags, client)
            .await
    }

    /// #313: compile SEVERAL documents in one request, which is the shape /action/compile has
    /// always taken — the singular form above was posting a one-element array. The CLI needs the
    /// plural to compile an expanded wildcard the way `iris_compile` does: one request, so the
    /// compiler sees the whole set and resolves dependencies between them, rather than N requests
    /// whose order decides whether a dependent compiles.
    pub async fn compile_documents(
        &self,
        doc_names: &[&str],
        namespace: &str,
        flags: &str,
        client: &reqwest::Client,
    ) -> anyhow::Result<CompileResult> {
        let compile_url = self.versioned_ns_url(
            namespace,
            &format!("/action/compile?flags={}", urlencoding::encode(flags)),
        );
        let resp = client
            .post(&compile_url)
            .basic_auth(&self.username, Some(&self.password))
            .json(&serde_json::json!(doc_names))
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            return Err(anyhow::Error::new(AtelierHttpError::new(
                status,
                compile_url,
                "",
                format!("compile HTTP {}", status),
            )));
        }
        let body: serde_json::Value = resp.json().await.unwrap_or_default();
        let console: Vec<String> = body["console"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        // Issue #80: the console loop lived here, in iris_compile and in iris_doc, and the
        // fix reached two of the three. One shared assembly now, so they cannot drift.
        let errors = crate::tools::compile_error_list(&body, &console);
        Ok(CompileResult { errors, console })
    }

    /// Short-timeout client used only for the startup probe — a down/unreachable IRIS
    /// should fail fast (5s connect / 10s total) instead of stalling startup for the
    /// 30s general-client timeout (issue #21, upstream #85).
    ///
    /// Its cookies go to `store`, a store of the probe's own: the probe's requests share one CSP
    /// session, which [`Self::keep_probe_session`] then hands over or ends. Not a shared store,
    /// because IRIS reads `CSPSESSIONID` before the `Authorization` header: a probe sent with an
    /// earlier session's cookie would ride on it, and a wrong password would read as accepted
    /// (#101).
    pub fn probe_client(
        store: std::sync::Arc<crate::iris::csp_session::CspSessionStore>,
    ) -> anyhow::Result<reqwest::Client> {
        Ok(crate::iris::user_agent::iris_client_builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(10))
            .danger_accept_invalid_certs(tls_checks_off())
            .cookie_provider(store)
            .build()?)
    }

    /// iris-legacy-kit#14: one CSP session per server, from its first request to its exit.
    ///
    /// The probe used to end its session, and the server's first call then opened another: two
    /// sessions per server start, both left open on Caché, which ignored the logout. A user's CSP
    /// connections share one licence unit up to 25, so with one session per server, 25 servers or
    /// subagents of one user on one workstation hold one unit, and none is held past their exit.
    ///
    /// The probe's session goes to the stores this connection's later calls use: the process's
    /// shared store (the server's client, `hook post-edit`, `compile`) and the store of this
    /// identity (the interop and admin handlers). Each ends it at exit, once. A store that already
    /// holds a session for this application keeps its own (a re-probe after a config reload), and
    /// when neither takes the probe's session the probe ends it, as it always did.
    async fn keep_probe_session(
        &self,
        probe: &crate::iris::csp_session::CspSessionStore,
        client: &reqwest::Client,
    ) {
        use crate::iris::csp_session;
        let root = self.atelier_url("/");
        if !probe.has_session_for(&root) {
            return;
        }
        let mut kept = false;
        for store in [
            csp_session::shared_store(),
            csp_session::store_for(&self.base_url, &self.username),
        ] {
            if !store.has_session_for(&root) {
                probe.hand_over(&store);
                kept = true;
            }
        }
        if !kept {
            // Not `end_session`: its `forget_everywhere` would also drop the sessions the other
            // stores still hold, which then would never be logged out.
            let url = self.atelier_url(&format!("/?{}", csp_session::LOGOUT_QUERY));
            match client.get(&url).send().await {
                Ok(resp) => tracing::debug!("probe's CSP session ended (HTTP {})", resp.status()),
                Err(e) => tracing::debug!("could not end the probe's CSP session: {e}"),
            }
        }
    }

    /// The settings every Atelier client shares, before its cookie store is chosen.
    fn atelier_client_builder() -> reqwest::ClientBuilder {
        // #504: every Atelier client says who it is; see `user_agent`.
        crate::iris::user_agent::iris_client_builder()
            .timeout(std::time::Duration::from_secs(30))
            .danger_accept_invalid_certs(tls_checks_off())
            .tcp_keepalive(std::time::Duration::from_secs(20)) // prevent NAT/firewall from silently dropping idle connections (#44)
    }

    /// Build a reqwest Client suitable for Atelier REST calls, for a caller with no connection in
    /// hand (the server's shared client, `hook post-edit`, `compile`).
    /// TLS certificate validation is enabled by default; set `IRIS_INSECURE=true` to disable.
    ///
    /// Its cookies go to the process's shared store, so its session is recorded and ended when the
    /// process exits (#438); within the process it reuses one session (#43).
    pub fn http_client() -> anyhow::Result<reqwest::Client> {
        Ok(Self::atelier_client_builder()
            .cookie_provider(crate::iris::csp_session::shared_store())
            .build()?)
    }

    /// A client for one call on this connection, which rides on the CSP session of this
    /// connection's identity (#438).
    ///
    /// The interop and admin handlers build a client per call. Each used to start with an empty
    /// jar, so each call opened a session that held a licence connection until the web
    /// application's timeout. Every client built here shares the store of (`base_url`,
    /// `username`): one session per identity for the life of the process, ended when it exits.
    pub fn session_client(&self) -> anyhow::Result<reqwest::Client> {
        Ok(Self::atelier_client_builder()
            .cookie_provider(crate::iris::csp_session::store_for(
                &self.base_url,
                &self.username,
            ))
            .build()?)
    }

    /// End the CSP session that `client`'s cookie names, for a process that lives for one call
    /// (`hook post-edit`, `compile`) and is done with it.
    ///
    /// #43 keeps ONE session for the life of a client. A process that exits leaves that session
    /// open until the web application's timeout (3600 s for `/api/atelier` by default), and with
    /// a licence that counts users every open session is a connection: up to
    /// `$SYSTEM.License.MaxConnections()` (25) share the user's unit, and past that the user
    /// takes one unit per connection. A hook run per edit therefore spent the licence in about
    /// an hour of editing. [`LOGOUT_QUERY`] ends the session at once, on IRIS and on Caché.
    ///
    /// [`LOGOUT_QUERY`]: crate::iris::csp_session::LOGOUT_QUERY
    ///
    /// IRIS answers the logout with a 401 and no body: that is its normal reply, and nothing is
    /// decided on it. Best effort, by design — a session this fails to end still times out on
    /// its own, so a failure here is logged, never reported as the caller's outcome.
    pub async fn end_session(&self, client: &reqwest::Client) {
        let url = self.atelier_url(&format!("/?{}", crate::iris::csp_session::LOGOUT_QUERY));
        match client.get(&url).send().await {
            Ok(resp) => {
                tracing::debug!("CSP session ended (HTTP {})", resp.status());
                // Already ended: the logout at exit (#438) must not send its stale cookie again.
                crate::iris::csp_session::forget_everywhere(&url);
            }
            Err(e) => tracing::debug!("could not end the CSP session: {e}"),
        }
    }

    /// Test accessor for build_exec_class. Exposed for integration tests.
    #[doc(hidden)]
    pub fn build_exec_class_for_test(class_name: &str, code: &str) -> Vec<String> {
        Self::build_exec_class(class_name, code)
    }
}

/// #501: the ONE resolver every HTTP client asks; `tls_resolver_is_the_only_switch` (below) fails
/// on a client built with the switch hard-coded.
///
/// Whether TLS certificate checks are off: `IRIS_INSECURE=true` (or `1`), or
/// `IRIS_TLS_VERIFY=false` (or `0`). On by default.
pub fn tls_checks_off() -> bool {
    std::env::var("IRIS_INSECURE")
        .ok()
        .map(|v| v == "true" || v == "1")
        .unwrap_or_else(|| {
            std::env::var("IRIS_TLS_VERIFY")
                .map(|v| v == "false" || v == "0")
                .unwrap_or(false)
        })
}

/// Read the SystemMode query's reply. Measured on IRIS 2026.1: an unset `^%SYS("SystemMode")`
/// answers HTTP 200 with no error and ZERO rows, and a set one answers one row carrying `Value`.
/// So zero rows is a real "not set", and anything that is not a clean 2xx with a `content` array
/// is a read that failed, which must not be reported as "not set".
pub(crate) fn system_mode_from_reply(status: u16, body: Option<&serde_json::Value>) -> SystemMode {
    let Some(body) = body else {
        tracing::warn!("SystemMode could not be read: HTTP {status} with no JSON body");
        return SystemMode::Unreadable;
    };
    let errors = body["status"]["errors"]
        .as_array()
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    let Some(rows) = body["result"]["content"].as_array() else {
        tracing::warn!("SystemMode could not be read: HTTP {status}, no rows array: {body}");
        return SystemMode::Unreadable;
    };
    if !(200..300).contains(&status) || errors {
        tracing::warn!("SystemMode could not be read: HTTP {status}: {body}");
        return SystemMode::Unreadable;
    }
    match rows.first() {
        None => SystemMode::Unknown,
        Some(row) => system_mode_from_global(row["Value"].as_str().unwrap_or_default()),
    }
}

/// Map a raw `^%SYS("SystemMode")` value onto a [`SystemMode`].
///
/// Split out of `detect_system_mode` so the mapping is testable without an HTTP mock: #320 lived
/// entirely in these string comparisons, and nothing could assert on them while they were buried
/// inside an async request.
///
/// **#320 — why this uppercases.** IRIS documents the SystemMode values in UPPER CASE (`LIVE`,
/// `TEST`, `DEVELOPMENT`, `FAILOVER`), so the title-case literals this used to match — `"Live"`,
/// `"Development"`, `"Test"` — were the one spelling a real instance is least likely to report. A
/// production instance whose global reads `"LIVE"` therefore fell through to [`SystemMode::Unknown`],
/// and `Unknown` defers to [`is_production_namespace`] below — so writes were **allowed on a live
/// system** unless its namespace happened to be spelled `PROD`/`PRODUCTION`/`LIVE`/`PRD`. A live
/// instance serving namespace `APP` was writable.
///
/// The asymmetry is the whole bug: `is_production_namespace` has always uppercased before comparing,
/// and `is_production_namespace_case_insensitive` asserts that it does. One half of the same
/// decision knew that casing varies in the field and the other half did not. Both normalisations now
/// sit here together, so a future reader cannot fix one without seeing the other.
fn system_mode_from_global(raw: &str) -> SystemMode {
    match raw.trim().to_uppercase().as_str() {
        "LIVE" => SystemMode::Live,
        "DEVELOPMENT" => SystemMode::Development,
        "TEST" => SystemMode::Test,
        "FAILOVER" => SystemMode::Failover,
        // Deliberately PERMISSIVE, and deliberately not split any further.
        //
        // Anything we do not recognise — a wording no one documented (`"DEV ENVIRONMENT"` is a real
        // observed value), or an empty value — lands here and falls back to the namespace
        // heuristic rather than refusing to write. A throwaway container usually has no SystemMode
        // set at all, so failing closed on an unrecognised mode would break the common case to
        // protect an uncommon one.
        //
        // A read that FAILED no longer arrives here: [`system_mode_from_reply`] makes it
        // [`SystemMode::Unreadable`]. The gate still treats the two alike, but `check_config` can
        // now tell them apart. `FAILOVER`, the fourth documented value, is matched above.
        _ => SystemMode::Unknown,
    }
}

/// Returns true if the namespace name looks like a production namespace.
/// Used as fallback when SystemMode is Unknown (community edition or unconfigured).
///
/// See [`system_mode_from_global`] above: this function's case-insensitivity is the behaviour that
/// the mode match was missing.
/// An EXPLICIT read-only request, independent of what the instance looks like.
///
/// #303. The inferred write gate ([`IrisConnection::is_write_allowed`]) answers *"does this instance
/// look like production?"* — a safety guess from `SystemMode` and a namespace heuristic. This answers
/// a different question: *"the operator asked for read-only"*. That is not a guess, so no heuristic
/// and no `IRIS_ALLOW_PROD` may override it.
///
/// Two levels, because "can it change my code?" and "can it touch my instance at all?" are different
/// questions and only the asker knows which one they mean. The ten tools in `GENERATOR_WRITE_TOOLS`
/// are read-only in INTENT but PUT, compile and delete a scratch class in `IrisDevTmp` to answer,
/// because the data they read has no SQL projection to reach it through. `Soft` keeps them; `Strict`
/// refuses them.
///
/// Neither level replaces SELECT-only grants on the MCP's IRIS user. These are enforced in this
/// server; privileges are enforced by the database. For an instance that genuinely must not be
/// written, do both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadOnlyMode {
    /// No explicit request — the inferred gate decides, exactly as it did before this existed.
    #[default]
    Off,
    /// Every declared mutator is refused. The scratch-class readers still answer, and still write.
    Soft,
    /// Also refuses anything that writes a scratch class to answer.
    Strict,
}

impl ReadOnlyMode {
    /// Whether an explicit request is in force at all. `Off` means "ask the inferred gate".
    pub fn is_read_only(self) -> bool {
        !matches!(self, ReadOnlyMode::Off)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ReadOnlyMode::Off => "off",
            ReadOnlyMode::Soft => "soft",
            ReadOnlyMode::Strict => "strict",
        }
    }
}

/// Resolve the mode from a variable getter.
///
/// Taking a getter rather than reading `std::env` directly is what makes the PRECEDENCE testable
/// without mutating process environment. Tests that set shared env already race each other here —
/// `admin_unit_tests::write_not_allowed_without_env` is the known case — and precedence is the part
/// most worth pinning, so it is pinned by a pure function instead.
pub(crate) fn resolve_read_only_mode(get: impl Fn(&str) -> Option<String>) -> ReadOnlyMode {
    let on = |name: &str| {
        get(name)
            .map(|v| {
                let v = v.trim().to_ascii_lowercase();
                v == "1" || v == "true" || v == "yes"
            })
            .unwrap_or(false)
    };
    // Strict beats soft: asking for both is asking for the stronger one, never the weaker.
    if on("IRIS_STRICT_READ_ONLY") {
        return ReadOnlyMode::Strict;
    }
    if on("IRIS_SOFT_READ_ONLY") {
        return ReadOnlyMode::Soft;
    }
    ReadOnlyMode::Off
}

/// This process's read-only mode, resolved once.
///
/// Once, deliberately: `is_write_allowed` reads `IRIS_ALLOW_PROD` from the environment on every
/// call, and a gate that can change answer mid-process is a gate that cannot be reasoned about. A
/// request made at startup holds for the life of the server.
pub fn read_only_mode() -> ReadOnlyMode {
    static MODE: std::sync::OnceLock<ReadOnlyMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| resolve_read_only_mode(|k| std::env::var(k).ok()))
}

/// The write decision, as a pure function of everything that feeds it.
///
/// Extracted so the PRECEDENCE can be tested without mutating process environment.
/// [`read_only_mode`] is cached for the life of the process — deliberately, since a gate that can
/// change its answer mid-run cannot be reasoned about — which also means no in-process test can vary
/// it. A pure function is the only honest way to pin the order, and the order is the part that
/// decides whether asking for read-only is trustworthy.
///
/// #303 precedence, strongest first:
/// `IRIS_STRICT_READ_ONLY` > `IRIS_SOFT_READ_ONLY` > `IRIS_ALLOW_PROD` > the inferred gate.
///
/// The last two lines of that chain are unchanged, so a deployment setting neither new variable
/// behaves exactly as it did before this existed.
pub(crate) fn write_allowed_with(
    requested: ReadOnlyMode,
    system_mode: &SystemMode,
    namespace: &str,
    allow_prod: bool,
) -> bool {
    // An explicit request is not a guess and nothing below may override it. If `allow_prod` won
    // here, an operator with IRIS_ALLOW_PROD exported — precisely the environment where asking for
    // read-only matters — would silently get writes while believing they had asked for none.
    if requested.is_read_only() {
        return false;
    }
    if allow_prod {
        return true;
    }
    match system_mode {
        SystemMode::Live | SystemMode::Failover => false,
        SystemMode::Development | SystemMode::Test => true,
        // Unreadable behaves as Unknown, deliberately: failing closed would refuse writes to every
        // instance whose user cannot read %SYS, which is a decision for its own change.
        SystemMode::Unknown | SystemMode::Unreadable => !is_production_namespace(namespace),
    }
}

fn is_production_namespace(ns: &str) -> bool {
    let upper = ns.to_uppercase();
    matches!(upper.as_str(), "PROD" | "PRODUCTION" | "LIVE" | "PRD")
}

/// FR-006: Strip IRIS session banner and prompt lines from docker exec stdout.
///
/// IRIS session output looks like:
///   Copyright (c) 2024 InterSystems Corporation
///   All rights reserved.
///   IRIS for UNIX ... 2024.1 ...
///   USER>
///   <code output lines>
///   USER>
///
/// We strip banner lines and bare prompt lines (lines that are ONLY a prompt, no content).
/// Lines that start with a prompt prefix but have content after it are kept.
pub fn strip_iris_banner(output: &str) -> String {
    let mut result_lines: Vec<&str> = Vec::new();

    // Banner-text rules only apply before the first prompt is seen — after that, a line
    // like "IRIS for UNIX ..." is legitimate `Write $ZVersion` output, not the
    // connect-time banner, and must not be stripped (issue #20, upstream 37fdc95).
    let mut seen_prompt = false;

    for line in output.lines() {
        let trimmed = line.trim();

        if !seen_prompt
            && (trimmed.starts_with("Copyright")
                || trimmed.contains("InterSystems Corporation")
                || trimmed.starts_with("All rights reserved")
                || trimmed.starts_with("IRIS for ")
                || trimmed.starts_with("Cache for ")
                || trimmed.starts_with("Ensemble for ")
                // IRIS 2026.2+ prints "Node: <hostname>, Instance: IRIS" on session
                // connect. Without this, its embedded ':' gets misparsed as a name:code
                // pair by callers like parse_status_response ("Node" became the
                // production name).
                || (trimmed.starts_with("Node: ") && trimmed.contains(", Instance:")))
        {
            continue;
        }

        // Strip bare prompt-only lines: lines that are just "USER>", "IRIS>", "%SYS>", etc.
        // A bare prompt line has no content beyond the prompt token.
        if is_bare_prompt_line(trimmed) {
            seen_prompt = true;
            continue;
        }

        // #466: a continuation prompt (`USER 1S1>`) is printed when multi-line code leaves a block
        // open. It is only recognised AFTER a plain prompt: output that never went through
        // `iris session` has no prompts, and a line of that shape in it is data.
        if seen_prompt && is_continuation_prompt_line(trimmed) {
            continue;
        }

        result_lines.push(line);
    }

    // Remove leading blank lines
    while result_lines
        .first()
        .map(|l: &&str| l.trim().is_empty())
        .unwrap_or(false)
    {
        result_lines.remove(0);
    }
    // Remove trailing blank lines
    while result_lines
        .last()
        .map(|l: &&str| l.trim().is_empty())
        .unwrap_or(false)
    {
        result_lines.pop();
    }

    result_lines.join("\n")
}

/// The prompt's namespace token: optional `%`, then 1..=16 of `[A-Za-z0-9_]`.
fn is_prompt_namespace(token: &str) -> bool {
    // Allow optional leading '%'
    let token = token.strip_prefix('%').unwrap_or(token);
    !token.is_empty()
        && token.len() <= 16
        && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Drop an optional transaction-level decoration `TL<digits>:` from the front of a prompt.
/// `TL:USER>` and `TLx:USER>` carry no level, so they are not a decoration and are left alone.
fn strip_transaction_level(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("TL") {
        let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && rest[digits..].starts_with(':') {
            return &rest[digits + 1..];
        }
    }
    s
}

/// Returns true if the line is purely an IRIS session prompt with no following content.
/// Examples: "USER>", "IRIS>", "%SYS>", "USER> " (trailing space only), "TL1:USER>".
fn is_bare_prompt_line(s: &str) -> bool {
    // Strip trailing whitespace for the check
    let s = s.trim_end();
    let Some(body) = s.strip_suffix('>') else {
        return false;
    };
    is_prompt_namespace(strip_transaction_level(body))
}

/// Returns true for a terminal CONTINUATION prompt: `<NS> <n>S<m>>` or `<NS> <n>d<m>>` (a stack
/// or debug level counter after one space), optionally behind a `TL<n>:` prefix. Both counters
/// must be present — `USER 1S>`, `USER S1>` and `USER 1 S1>` are not prompts.
fn is_continuation_prompt_line(s: &str) -> bool {
    let s = s.trim_end();
    let Some(body) = s.strip_suffix('>') else {
        return false;
    };
    let Some((ns, level)) = strip_transaction_level(body).split_once(' ') else {
        return false;
    };
    if !is_prompt_namespace(ns) {
        return false;
    }
    let Some(at) = level.find(['S', 'd']) else {
        return false;
    };
    let (before, after) = (&level[..at], &level[at + 1..]);
    !before.is_empty()
        && !after.is_empty()
        && before.chars().all(|c| c.is_ascii_digit())
        && after.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod system_mode_tests {
    use super::*;

    // ── strip_iris_banner (issue #20, upstream 37fdc95) ──────────────────────
    /// I-3: the 2018.1 image's terminal, captured with piped code: the banner, then three
    /// refused logins.
    #[test]
    fn a_terminal_login_prompt_is_a_refusal_not_output() {
        let raw = "\nNode: 805adad793dd, Instance: IRIS\n\nUsername: \nPassword: \nAccess Denied\n\nUsername: \nPassword: \nAccess Denied\n\nUsername: \nAccess Denied\n";
        let why = docker_login_refused(raw).expect("a refusal");
        assert!(why.starts_with(DOCKER_LOGIN_REQUIRED), "{why}");
        assert!(why.contains("ran NOTHING"), "{why}");
    }

    #[test]
    fn output_that_mentions_a_login_is_still_output() {
        // A run whose own output names the words, after the prompt: not a refusal.
        let raw = "\nUSER>\nUsername: alice\nAccess Denied for bob\n\nUSER>\n";
        assert_eq!(docker_login_refused(raw), None);
        assert_eq!(docker_login_refused(""), None);
    }

    #[test]
    fn strip_iris_banner_removes_node_instance_line() {
        // IRIS 2026.2+ prints this on every `iris session` connect. Its embedded ':'
        // previously got misparsed as a name:code pair by callers like
        // interop::parse_status_response (production name came back as "Node").
        let raw = "\nNode: de17f22ad88c, Instance: IRIS\n\nUSER>\nIrisDevTest.CoverageProduction:1\n\nUSER>\n";
        let stripped = strip_iris_banner(raw);
        assert!(!stripped.contains("Node:"), "{stripped:?}");
        assert_eq!(stripped.trim(), "IrisDevTest.CoverageProduction:1");
    }

    #[test]
    fn strip_iris_banner_keeps_iris_for_line_after_first_prompt() {
        // `Write $ZVersion` legitimately outputs a string starting with "IRIS for
        // UNIX ..." — that must NOT be treated as the connect-time banner just
        // because it shares the prefix. Banner rules apply only before the first
        // prompt is seen.
        let raw = "\nNode: de17f22ad88c, Instance: IRIS\n\nUSER>\nIRIS for UNIX (Ubuntu Server LTS for ARM64 Containers) 2026.2.0L\n\nUSER>\n";
        let stripped = strip_iris_banner(raw);
        assert!(
            stripped.trim().starts_with("IRIS for UNIX"),
            "$ZVersion output must survive: {stripped:?}"
        );
    }

    // ── build_exec_class: $$$macros must resolve (issue #22, upstream 713c23c) ─
    #[test]
    fn build_exec_class_includes_occinclude() {
        let cls = IrisConnection::build_exec_class("User.T", "write $$$OK,!").join("\n");
        let inc = cls
            .find("Include %occInclude")
            .expect("Include line missing");
        let class_kw = cls.find("Class User.T").expect("Class line missing");
        assert!(inc < class_kw, "Include must precede the Class line");
    }

    // ── iris_execute generated-class shape (A2 silent-loss fix) ──────────────
    // The old class used `CodeMode = objectgenerator`, which ran user code at COMPILE
    // time; a bare top-level Quit/Return aborted the generator and silently produced
    // output:"" success:true. The fix puts user code in a separate RunUser() method.
    #[test]
    fn build_exec_class_no_objectgenerator_uses_runuser() {
        let cls = IrisConnection::build_exec_class("User.T", "write 1,! quit").join("\n");
        assert!(
            !cls.contains("objectgenerator"),
            "must NOT use CodeMode=objectgenerator:\n{cls}"
        );
        assert!(cls.contains("ClassMethod RunUser()"), "must define RunUser");
        assert!(
            cls.contains("Do ..RunUser()"),
            "Execute must call RunUser so a user Quit can't abort capture"
        );
        assert!(cls.contains("ClassMethod Execute() As %String [ SqlProc ]"));
        // user code must land inside RunUser, before Execute
        let run_idx = cls.find("ClassMethod RunUser()").unwrap();
        let exec_idx = cls.find("ClassMethod Execute()").unwrap();
        let user_idx = cls.find("write 1,! quit").expect("user code present");
        assert!(
            run_idx < user_idx && user_idx < exec_idx,
            "user code must be inside RunUser, before Execute"
        );
    }

    #[test]
    fn build_exec_class_encodes_newlines_for_transport() {
        let cls = IrisConnection::build_exec_class("User.T", "write 1").join("\n");
        assert!(
            cls.contains("$Replace(out,$Char(10),$Char(1))"),
            "newlines must be encoded as $C(1) for the rust-side decoder"
        );
    }

    fn conn(namespace: &str, mode: SystemMode) -> IrisConnection {
        let mut c = IrisConnection::new(
            "http://localhost:52773",
            namespace,
            "_SYSTEM",
            "SYS",
            DiscoverySource::EnvVar,
        );
        c.system_mode = mode;
        c
    }

    // T005 — SystemMode parsing
    #[test]
    fn system_mode_live_from_string() {
        // Simulates what detect_system_mode maps "Live" to
        assert_eq!(SystemMode::Live, SystemMode::Live);
        assert_ne!(SystemMode::Live, SystemMode::Unknown);
    }

    #[test]
    fn system_mode_default_is_unknown() {
        assert_eq!(SystemMode::default(), SystemMode::Unknown);
    }

    #[test]
    fn system_mode_development_ne_live() {
        assert_ne!(SystemMode::Development, SystemMode::Live);
    }

    // T006 — is_write_allowed()
    #[test]
    fn write_blocked_for_live() {
        let c = conn("USER", SystemMode::Live);
        // No IRIS_ALLOW_PROD set in this test
        std::env::remove_var("IRIS_ALLOW_PROD");
        assert!(!c.is_write_allowed());
    }

    #[test]
    fn write_allowed_for_development() {
        std::env::remove_var("IRIS_ALLOW_PROD");
        assert!(conn("USER", SystemMode::Development).is_write_allowed());
    }

    #[test]
    fn write_allowed_for_test_mode() {
        std::env::remove_var("IRIS_ALLOW_PROD");
        assert!(conn("USER", SystemMode::Test).is_write_allowed());
    }

    #[test]
    fn write_blocked_for_unknown_with_prod_namespace() {
        std::env::remove_var("IRIS_ALLOW_PROD");
        assert!(!conn("PROD", SystemMode::Unknown).is_write_allowed());
        assert!(!conn("PRODUCTION", SystemMode::Unknown).is_write_allowed());
        assert!(!conn("LIVE", SystemMode::Unknown).is_write_allowed());
        assert!(!conn("PRD", SystemMode::Unknown).is_write_allowed());
    }

    #[test]
    fn write_allowed_for_unknown_with_dev_namespace() {
        std::env::remove_var("IRIS_ALLOW_PROD");
        assert!(conn("USER", SystemMode::Unknown).is_write_allowed());
        assert!(conn("DEV", SystemMode::Unknown).is_write_allowed());
        assert!(conn("MYAPP", SystemMode::Unknown).is_write_allowed());
    }

    #[test]
    fn is_write_allowed_logic_direct() {
        // Test the override logic directly without touching process env vars.
        // The env var branch is: if IRIS_ALLOW_PROD is "1" or "true" → return true.
        // We verify the non-override paths only (env-based override tested manually).
        assert!(!conn("LIVE", SystemMode::Unknown).is_write_allowed());
        assert!(!conn("PROD", SystemMode::Live).is_write_allowed());
        assert!(conn("DEV", SystemMode::Development).is_write_allowed());
    }

    // ── #320: SystemMode mapping ──────────────────────────────────────────────

    /// THE security property, and the one that was false before #320.
    ///
    /// IRIS documents the value as `LIVE`. The old match compared against `"Live"`, so a live
    /// instance became `Unknown`, and `Unknown` asks only whether the NAMESPACE looks like
    /// production. Namespace `APP` does not — so this returned `true` and the write gate opened on a
    /// production system. Nothing else in the chain would have caught it.
    #[test]
    fn an_uppercase_live_instance_refuses_writes_even_in_an_innocent_namespace() {
        std::env::remove_var("IRIS_ALLOW_PROD");
        // Every casing, not just the documented one: with `"LIVE"` alone this assertion survives a
        // mutation that drops the `.to_uppercase()` while leaving the arms uppercase, which is
        // exactly the normalisation the fix consists of.
        for raw in ["LIVE", "Live", "live", "LiVe"] {
            for ns in ["APP", "USER", "MYAPP", "INTEROP"] {
                let c = conn(ns, system_mode_from_global(raw));
                assert!(
                    !c.is_write_allowed(),
                    "namespace {ns} on a {raw:?} instance must refuse writes; before #320 this was \
                     allowed, because the mode did not match the literal \"Live\" and fell through \
                     to Unknown, where only the namespace NAME is consulted"
                );
            }
        }
    }

    /// The casings a real instance might report. `"Live"` is included so the fix is a superset of the
    /// old behaviour rather than a replacement of it.
    #[test]
    fn live_is_recognised_in_every_casing() {
        for raw in ["LIVE", "Live", "live", "lIvE", "  LIVE  "] {
            assert_eq!(
                system_mode_from_global(raw),
                SystemMode::Live,
                "{raw:?} must be recognised as Live"
            );
        }
    }

    /// The control: the other two documented values must still map, or the test above would pass on
    /// a function that answers `Live` for everything and locks every instance out of writing.
    #[test]
    fn the_other_documented_modes_still_map_and_are_writable() {
        std::env::remove_var("IRIS_ALLOW_PROD");
        for raw in ["DEVELOPMENT", "Development", "development"] {
            assert_eq!(
                system_mode_from_global(raw),
                SystemMode::Development,
                "{raw:?}"
            );
        }
        for raw in ["TEST", "Test", "test"] {
            assert_eq!(system_mode_from_global(raw), SystemMode::Test, "{raw:?}");
        }
        assert!(conn("APP", system_mode_from_global("DEVELOPMENT")).is_write_allowed());
        assert!(conn("APP", system_mode_from_global("TEST")).is_write_allowed());
    }

    /// FAILOVER is read as its own mode and locks writes in every namespace, as LIVE does.
    #[test]
    fn failover_locks_writes_like_live() {
        std::env::remove_var("IRIS_ALLOW_PROD");
        for raw in ["FAILOVER", "failover", " Failover "] {
            assert_eq!(
                system_mode_from_global(raw),
                SystemMode::Failover,
                "{raw:?}"
            );
            assert!(
                !conn("APP", system_mode_from_global(raw)).is_write_allowed(),
                "{raw:?}"
            );
        }
    }

    /// Measured reply shapes of the SystemMode query: zero rows is "not set", one row is a value,
    /// and every failed read is Unreadable, never "not set".
    #[test]
    fn the_mode_reply_tells_unset_from_unreadable() {
        let ok = |content: serde_json::Value| serde_json::json!({"status": {"errors": []}, "console": [], "result": {"content": content}});
        assert_eq!(
            system_mode_from_reply(200, Some(&ok(serde_json::json!([{"Value": "LIVE"}])))),
            SystemMode::Live
        );
        assert_eq!(
            system_mode_from_reply(200, Some(&ok(serde_json::json!([])))),
            SystemMode::Unknown
        );
        assert_eq!(system_mode_from_reply(401, None), SystemMode::Unreadable);
        assert_eq!(
            system_mode_from_reply(500, Some(&ok(serde_json::json!([])))),
            SystemMode::Unreadable
        );
        let sql_error = serde_json::json!({"status": {"errors": [{"error": "ERROR #5540"}]},
                                           "result": {"content": []}});
        assert_eq!(
            system_mode_from_reply(200, Some(&sql_error)),
            SystemMode::Unreadable
        );
        assert_eq!(
            system_mode_from_reply(200, Some(&serde_json::json!({"result": {}}))),
            SystemMode::Unreadable
        );
        std::env::remove_var("IRIS_ALLOW_PROD");
        assert!(conn("APP", SystemMode::Unreadable).is_write_allowed());
        assert!(!conn("PROD", SystemMode::Unreadable).is_write_allowed());
    }

    /// A read that never got an answer is Unreadable, not "not set". Port 9 refuses on every
    /// machine, so the request fails at the transport.
    #[tokio::test]
    async fn a_mode_read_that_gets_no_answer_is_unreadable() {
        let c = IrisConnection::new(
            "http://127.0.0.1:9",
            "USER",
            "_SYSTEM",
            "SYS",
            DiscoverySource::ExplicitFlag,
        );
        let client = reqwest::Client::new();
        assert_eq!(c.detect_system_mode(&client).await, SystemMode::Unreadable);
    }

    /// Pins the decision recorded on #320: an unrecognised mode stays PERMISSIVE. A throwaway
    /// container often reports a wording nobody documented, or nothing at all, and refusing to write
    /// to it would break the common case. The namespace heuristic remains the backstop — which is
    /// why this test asserts BOTH directions, not just the permissive one.
    #[test]
    fn an_unrecognised_mode_stays_permissive_but_keeps_the_namespace_backstop() {
        std::env::remove_var("IRIS_ALLOW_PROD");
        for raw in ["DEV ENVIRONMENT", "", "   ", "whatever"] {
            assert_eq!(
                system_mode_from_global(raw),
                SystemMode::Unknown,
                "{raw:?} must be Unknown"
            );
            assert!(
                conn("APP", system_mode_from_global(raw)).is_write_allowed(),
                "{raw:?} in a harmless namespace must stay writable — a docker throwaway rarely \
                 sets SystemMode at all"
            );
            assert!(
                !conn("PROD", system_mode_from_global(raw)).is_write_allowed(),
                "{raw:?} must still be refused in a production-NAMED namespace — dropping that \
                 backstop was never part of the #320 decision"
            );
        }
    }

    #[test]
    fn is_production_namespace_case_insensitive() {
        assert!(is_production_namespace("prod"));
        assert!(is_production_namespace("PROD"));
        assert!(is_production_namespace("Production"));
        assert!(is_production_namespace("LIVE"));
        assert!(is_production_namespace("live"));
        assert!(is_production_namespace("PRD"));
        assert!(!is_production_namespace("USER"));
        assert!(!is_production_namespace("DEV"));
        assert!(!is_production_namespace("MYAPP"));
    }
}

// ── Issues #101 / #102: the query path must not destroy what IRIS said ───────
/// #362: the retry predicate, pinned where behaviour cannot pin it.
///
/// `a_five_hundred_on_the_query_step_is_retried` in `tests/generator_sqlproc_failure.rs` proves the
/// query step retries at all — that is the part that was genuinely broken. It cannot prove the
/// predicate reads the STATUS, because every 5xx message this file builds also contains the literal
/// "HTTP 5", so the old text match and the new status check agree on every input the code produces.
/// These construct the inputs a reworded message would produce, where they disagree.
#[cfg(test)]
mod retryable_attempt_tests {
    use super::*;

    fn atelier_err(status: u16, message: &str) -> anyhow::Error {
        anyhow::Error::new(AtelierHttpError::new(
            reqwest::StatusCode::from_u16(status).expect("a valid status"),
            "http://localhost/api/atelier/v1/USER/action/query",
            "",
            message,
        ))
    }

    #[test]
    fn a_five_hundred_is_retryable_however_its_message_is_worded() {
        // THE DISTINGUISHING CASE. No "HTTP 5" anywhere in the text, so the predicate this
        // replaced answered `false` and the attempt was silently not retried.
        let e = atelier_err(503, "the gateway is restarting, try later");
        assert!(
            retryable_attempt(&e),
            "a 503 is retryable because of its STATUS; reading the message means a reword turns \
             retries off without a test noticing"
        );
        // CONTROL: the text matcher really would have missed it, so the case above is not
        // hypothetical.
        assert!(
            !e.to_string().contains("HTTP 5"),
            "this fixture only distinguishes the two predicates if its text lacks the old needle"
        );
    }

    #[test]
    fn a_four_hundred_is_not_retryable_even_when_its_message_mentions_http_five() {
        // The mirror: text that would fool the old matcher into retrying a client error forever.
        let e = atelier_err(404, "no route matched; upstream said HTTP 502 earlier");
        assert!(
            !retryable_attempt(&e),
            "a 404 is deterministic — repeating it cannot change the answer"
        );
    }

    #[test]
    fn a_transport_failure_is_still_retryable() {
        // Not an AtelierHttpError at all: no status to read, so the text is all there is, and that
        // arm is deliberately unchanged.
        let e = anyhow::anyhow!("error sending request for url (http://localhost:52773/)");
        assert!(
            retryable_attempt(&e),
            "a dropped connection is worth repeating"
        );
    }

    #[test]
    fn a_deterministic_iris_error_is_not_retryable() {
        // What #362 makes reachable: a SqlProc failure now arrives as an Err. Repeating it would
        // re-run the whole PUT/compile/query cycle to get the same SQLCODE back.
        let e = anyhow::anyhow!("the generated SqlProc failed: ERROR #5540: SQLCODE: -400");
        assert!(
            !retryable_attempt(&e),
            "a SQLCODE is a verdict about the code, not a transient fault"
        );
    }
}

/// #303: the two explicit read-only levels, and the precedence that makes them trustworthy.
///
/// All of this is asserted through the pure functions, with no process environment touched. That is
/// not convenience: `read_only_mode()` caches for the life of the process on purpose, so an
/// in-process test cannot vary it, and tests here that set shared env would race each other the way
/// `admin_unit_tests::write_not_allowed_without_env` already does.
#[cfg(test)]
mod read_only_mode_tests {
    use super::*;

    /// A getter over a fixed list, standing in for the environment. Owns its data so the closure
    /// borrows nothing — the point is to resolve a mode without touching `std::env` at all.
    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| {
            owned
                .iter()
                .find(|(name, _)| name == k)
                .map(|(_, v)| v.clone())
        }
    }

    #[test]
    fn nothing_requested_leaves_the_inferred_gate_in_charge() {
        assert_eq!(resolve_read_only_mode(env(&[])), ReadOnlyMode::Off);
        // A deployment that sets neither variable must behave exactly as it did before #303, so
        // this is the row that says the change is additive.
        assert!(!ReadOnlyMode::Off.is_read_only());
    }

    #[test]
    fn each_level_resolves_to_itself() {
        assert_eq!(
            resolve_read_only_mode(env(&[("IRIS_SOFT_READ_ONLY", "1")])),
            ReadOnlyMode::Soft
        );
        assert_eq!(
            resolve_read_only_mode(env(&[("IRIS_STRICT_READ_ONLY", "1")])),
            ReadOnlyMode::Strict
        );
    }

    #[test]
    fn strict_beats_soft_when_both_are_asked_for() {
        let both = [("IRIS_SOFT_READ_ONLY", "1"), ("IRIS_STRICT_READ_ONLY", "1")];
        assert_eq!(
            resolve_read_only_mode(env(&both)),
            ReadOnlyMode::Strict,
            "asking for both is asking for the stronger one — resolving to soft would quietly \
             grant the scratch-class writes that strict was set to refuse"
        );
    }

    #[test]
    fn an_explicit_request_beats_allow_prod() {
        // THE precedence that decides whether asking for read-only means anything. IRIS_ALLOW_PROD
        // forces writes on, and an operator with it exported is exactly who most needs the request
        // honoured.
        for requested in [ReadOnlyMode::Soft, ReadOnlyMode::Strict] {
            assert!(
                !write_allowed_with(requested, &SystemMode::Development, "USER", true),
                "{requested:?} must refuse writes even with IRIS_ALLOW_PROD set"
            );
        }
    }

    #[test]
    fn allow_prod_still_wins_when_no_read_only_was_requested() {
        // CONTROL for the test above. Without this, "an explicit request beats allow_prod" is also
        // satisfied by a gate that simply never allows writes, which would be a different bug.
        assert!(
            write_allowed_with(ReadOnlyMode::Off, &SystemMode::Live, "PROD", true),
            "IRIS_ALLOW_PROD must still override the heuristic when nothing was requested"
        );
    }

    #[test]
    fn the_inferred_gate_is_untouched() {
        // The pre-#303 truth table, re-asserted so a change to the new precedence cannot quietly
        // alter the old behaviour underneath it.
        let off = ReadOnlyMode::Off;
        assert!(!write_allowed_with(off, &SystemMode::Live, "USER", false));
        assert!(write_allowed_with(
            off,
            &SystemMode::Development,
            "USER",
            false
        ));
        assert!(write_allowed_with(off, &SystemMode::Test, "USER", false));
        assert!(write_allowed_with(off, &SystemMode::Unknown, "USER", false));
        assert!(!write_allowed_with(
            off,
            &SystemMode::Unknown,
            "PROD",
            false
        ));
        assert!(!write_allowed_with(
            off,
            &SystemMode::Unknown,
            "production",
            false
        ));
    }

    #[test]
    fn only_affirmative_values_turn_a_level_on() {
        for on in ["1", "true", "TRUE", "yes", " 1 "] {
            assert_eq!(
                resolve_read_only_mode(env(&[("IRIS_STRICT_READ_ONLY", on)])),
                ReadOnlyMode::Strict,
                "{on:?} should request strict"
            );
        }
        // An unset variable and an explicitly negative one must give the same answer: a deployment
        // that writes IRIS_STRICT_READ_ONLY=0 into a config has NOT asked for read-only, and
        // treating any non-empty value as truthy is how that becomes a silent surprise.
        for off in ["0", "false", "no", "", "off"] {
            assert_eq!(
                resolve_read_only_mode(env(&[("IRIS_STRICT_READ_ONLY", off)])),
                ReadOnlyMode::Off,
                "{off:?} must not request strict"
            );
        }
    }
}

#[cfg(test)]
mod docker_exec_failure_tests {
    use super::docker_exec_failure;

    /// #362's shape one layer below the tools, and the reason `iris_execute` can now hand the
    /// docker leg a `<MAXSTRING>` fall-through without lying about the outcome.
    ///
    /// `execute()` discarded the child's exit status, so a `docker exec` that failed — missing or
    /// stopped container, daemon down — arrived as `Ok("")`, which is byte-identical to a script
    /// that ran and wrote nothing. The exit status is the ONLY thing that separates them.
    #[test]
    fn a_docker_exec_that_said_nothing_is_a_failure_not_an_empty_answer() {
        // #507: docker's own words name the case. Captured 2026-12-11 with Docker Desktop.
        let absent = docker_exec_failure(
            Some(1),
            "",
            "Error response from daemon: No such container: iris-zz\n",
        )
        .expect("a failure");
        assert!(absent.contains("does not exist"), "{absent}");
        assert!(absent.contains("No such container: iris-zz"), "{absent}");
        let stopped = docker_exec_failure(
            Some(1),
            "",
            "Error response from daemon: container 256ca72b is not running\n",
        )
        .expect("a failure");
        assert!(stopped.contains("is stopped"), "{stopped}");
        assert!(stopped.contains("docker start"), "{stopped}");

        // The two empties that used to be one value.
        assert!(
            docker_exec_failure(Some(0), "", "").is_none(),
            "exit 0 with no output is a side-effecting script that wrote nothing — unchanged"
        );
        let failed = docker_exec_failure(Some(1), "   \n", "")
            .expect("a non-zero exit with nothing on stdout is a failed exec, not an empty result");
        assert!(failed.contains("NOT run"), "{failed}");
        assert!(failed.contains("not an empty result"), "{failed}");
        // Killed by a signal: no exit code at all, same conclusion.
        assert!(
            docker_exec_failure(None, "", "").is_some(),
            "a child with no exit code produced nothing either"
        );

        // THE NARROWNESS CONTROL, and the assertion that matters most here. `iris session` can
        // exit non-zero for an abort whose text is on stdout — and that text is the ANSWER:
        // `runtime_abort_line` reads it and the envelope reports IRIS_RUNTIME_ERROR with the
        // output attached. Turning that into an `Err` would drop the very diagnosis this whole
        // chain is about, so a non-zero exit WITH output must stay `Ok`.
        assert!(
            docker_exec_failure(Some(1), "ERROR: <SYNTAX>zRunUser+1^IrisDevTmp.Run0.1", "")
                .is_none(),
            "a non-zero exit that produced output must stay Ok — the output is the diagnosis"
        );
        assert!(
            docker_exec_failure(Some(2), "42", "").is_none(),
            "and so must any other non-zero exit that actually said something"
        );
    }
}

#[cfg(test)]
mod atelier_http_error_tests {
    use super::*;
    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    async fn mount(server: &MockServer, tpl: ResponseTemplate) -> IrisConnection {
        Mock::given(method("POST"))
            .and(path_regex(r".*/action/query$"))
            .respond_with(tpl)
            .mount(server)
            .await;
        IrisConnection::new(
            server.uri(),
            "APP",
            "_SYSTEM",
            "SYS",
            DiscoverySource::EnvVar,
        )
    }

    async fn ask(tpl: ResponseTemplate) -> anyhow::Result<serde_json::Value> {
        let server = MockServer::start().await;
        let iris = mount(&server, tpl).await;
        iris.query("SELECT 1", vec![], "APP", &reqwest::Client::new())
            .await
    }

    /// The happy path is untouched.
    #[test]
    fn a_200_with_json_is_returned_verbatim() {
        rt().block_on(async {
            let body = serde_json::json!({"result": {"content": [{"n": 1}]}});
            let out = ask(ResponseTemplate::new(200).set_body_json(body.clone()))
                .await
                .expect("a 200 with a JSON body is a success");
            assert_eq!(out, body);
        });
    }

    /// Atelier reports SQL errors as 200 + `status.errors`. That message is the useful one
    /// and it still wins.
    #[test]
    fn a_200_carrying_status_errors_still_bails_with_the_atelier_message() {
        rt().block_on(async {
            let e = ask(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": {"errors": [{"error": "ERROR #5540: SQLCODE: -51"}]}
            })))
            .await
            .expect_err("status.errors is a failure");
            assert_eq!(e.to_string(), "ERROR #5540: SQLCODE: -51");
            assert!(
                atelier_status(&e).is_none(),
                "a SQL error is not an HTTP-status error"
            );
        });
    }

    /// THE TRAP this rewrite exists to avoid. A malformed query POST returns HTTP 400 with a
    /// REAL diagnostic in the body (verified live: `ERROR #16002: Invalid JSON Content`). A
    /// status-first `if !status.is_success() { bail!("HTTP {}") }` would swap one
    /// uninformative error for another — so the body is parsed FIRST and `status.errors` wins
    /// whatever the status is.
    #[test]
    fn a_400_carrying_a_diagnostic_reports_the_diagnostic_not_the_status() {
        rt().block_on(async {
            let e = ask(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "status": {"errors": [{"error": "ERROR #16002: Invalid JSON Content", "code": 16002}]}
            })))
            .await
            .expect_err("a 400 is a failure");
            assert_eq!(e.to_string(), "ERROR #16002: Invalid JSON Content");
            assert!(!e.to_string().contains("HTTP 400"), "{e}");
        });
    }

    /// The #102 P2 root cause: a missing-namespace 404 has a ZERO-BYTE body, so `resp.json()`
    /// reported EOF ("error decoding response body") and the status was destroyed. Every
    /// caller then said IRIS_UNREACHABLE about an instance that had just answered.
    #[test]
    fn a_404_with_an_empty_body_keeps_its_status_and_url() {
        rt().block_on(async {
            let server = MockServer::start().await;
            let iris = mount(&server, ResponseTemplate::new(404)).await;
            let e = iris
                .query("SELECT 1", vec![], "ZZNOSUCHNS", &reqwest::Client::new())
                .await
                .expect_err("a 404 is a failure");
            let http = atelier_status(&e).expect("the status must survive as a typed error");
            assert_eq!(http.status, 404);
            assert!(http.url.contains("ZZNOSUCHNS"), "{}", http.url);
            assert!(e.to_string().contains("HTTP 404"), "{e}");
            assert!(
                !e.to_string().contains("error decoding response body"),
                "{e}"
            );
            assert_eq!(
                server.received_requests().await.unwrap().len(),
                1,
                "a 404 is deterministic — it must not be retried"
            );
        });
    }

    /// The #101 repro one layer down: a 401 body is not JSON, so this was the other way the
    /// status got destroyed.
    #[test]
    fn a_401_keeps_its_status_instead_of_becoming_a_decode_failure() {
        rt().block_on(async {
            let e = ask(ResponseTemplate::new(401).set_body_string("Unauthorized"))
                .await
                .expect_err("a 401 is a failure");
            let http = atelier_status(&e).expect("typed");
            assert_eq!(http.status, 401);
            assert_eq!(http.body, "Unauthorized");
            assert_eq!(
                crate::tools::envelope::auth_error_code(&e.to_string()),
                Some("IRIS_AUTH_FAILED"),
                "the message must stay classifiable: {e}"
            );
        });
    }

    /// The deliberate retry change. Before the typed error a 5xx surfaced as "error decoding
    /// response body", which matches none of `query()`'s retry substrings — so a 5xx was
    /// never retried despite the doc comment promising it. The predicate is structural now.
    #[test]
    fn a_5xx_is_retried_and_a_404_is_not() {
        rt().block_on(async {
            let server = MockServer::start().await;
            let iris = mount(&server, ResponseTemplate::new(503)).await;
            let e = iris
                .query("SELECT 1", vec![], "APP", &reqwest::Client::new())
                .await
                .expect_err("a 503 is a failure");
            assert_eq!(atelier_status(&e).map(|h| h.status), Some(503));
            assert_eq!(
                server.received_requests().await.unwrap().len(),
                3,
                "three attempts: the delay table has three entries"
            );
        });
    }

    /// A 2xx whose body is not JSON at all names the URL and shows what came back, instead of
    /// reqwest's opaque "error decoding response body".
    #[test]
    fn a_200_that_is_not_json_says_so() {
        rt().block_on(async {
            let e = ask(ResponseTemplate::new(200).set_body_string("<html>login</html>"))
                .await
                .expect_err("a non-JSON 200 cannot be a query result");
            assert!(e.to_string().contains("non-JSON response"), "{e}");
            assert!(e.to_string().contains("<html>login</html>"), "{e}");
        });
    }

    #[test]
    fn truncate_body_cuts_on_char_boundaries() {
        // A byte-wise cut inside a multi-byte sequence would panic.
        assert_eq!(truncate_body("  héllo  ", 3), "hél");
        assert_eq!(truncate_body("", 500), "");
    }
}

/// #288: the api-level mapping had three copies and no test. It decides the URL shape every later
/// request uses, so a disagreement between copies meant a connection addressing the wrong endpoints.
#[cfg(test)]
mod atelier_version_from_api_level_tests {
    use super::AtelierVersion;

    #[test]
    fn the_boundaries_are_where_the_shape_changes() {
        // Boundaries, because an off-by-one here is the whole failure mode: 8 and 2 are the first
        // levels of their shape, 7 and 1 the last of the one below.
        assert_eq!(AtelierVersion::from_api_level(Some(9)), AtelierVersion::V8);
        assert_eq!(AtelierVersion::from_api_level(Some(8)), AtelierVersion::V8);
        assert_eq!(AtelierVersion::from_api_level(Some(7)), AtelierVersion::V2);
        assert_eq!(AtelierVersion::from_api_level(Some(2)), AtelierVersion::V2);
        assert_eq!(AtelierVersion::from_api_level(Some(1)), AtelierVersion::V1);
        assert_eq!(AtelierVersion::from_api_level(Some(0)), AtelierVersion::V1);
    }

    /// A server that did not report an api level gets the OLDEST shape, not the newest. Guessing V8
    /// for a silent server would address endpoints it does not serve.
    #[test]
    fn a_missing_api_level_is_v1_not_v8() {
        assert_eq!(AtelierVersion::from_api_level(None), AtelierVersion::V1);
    }
}

#[cfg(test)]
mod captured_output_tests {
    //! An empty result SET and an empty result VALUE are different answers.
    //!
    //! Every body here is a measured Atelier response, not a constructed one. Taken from a live
    //! instance's `/api/atelier/v8/APP/action/query`:
    //!
    //! | query                         | HTTP | `status.errors` | `result.content`      |
    //! |-------------------------------|------|-----------------|-----------------------|
    //! | `SELECT 1 AS result WHERE 1=0`| 200  | `[]`            | `[]`                  |
    //! | `SELECT NULL AS result`       | 200  | `[]`            | `[{"result": ""}]`    |
    //! | `SELECT NoSuchFunc() AS result`| 200 | populated       | —                     |
    //!
    //! Row 2 is why the string case can keep reading `""` as an empty output: a SQL NULL does not
    //! arrive as JSON null, it arrives as the empty string, so a present row always carries a
    //! readable value. Row 1 is the case that had no reading of its own.
    use super::*;

    /// The control, and the case that breaks if the new one over-reaches: a script that wrote
    /// nothing is a SUCCESS with no output.
    #[test]
    fn a_row_holding_an_empty_string_is_an_empty_output() {
        let body = serde_json::json!({
            "status": {"errors": [], "summary": ""},
            "console": [],
            "result": {"content": [{"result": ""}]}
        });
        assert_eq!(
            captured_output(&body),
            CapturedOutput::Wrote(String::new()),
            "an empty VALUE is a real answer and must stay one"
        );
    }

    /// The defect, in the exact body a live instance returns for a query with no rows.
    #[test]
    fn a_reply_with_no_row_is_not_an_empty_output() {
        let body = serde_json::json!({
            "status": {"errors": [], "summary": ""},
            "console": [],
            "result": {"content": []}
        });
        assert_eq!(
            captured_output(&body),
            CapturedOutput::Unreadable(UnreadableOutput::NoRow),
            "no row is not an empty output — this reply says nothing about what the code wrote"
        );
    }

    /// `result` with no `content` key at all — the shape #362 recorded for a failing SqlProc, here
    /// without the `status.errors` that made that one separable.
    #[test]
    fn a_reply_with_no_content_key_is_not_an_empty_output() {
        let body = serde_json::json!({
            "status": {"errors": [], "summary": ""},
            "console": [],
            "result": {}
        });
        assert_eq!(
            captured_output(&body),
            CapturedOutput::Unreadable(UnreadableOutput::NoRow)
        );
    }

    #[test]
    fn a_row_without_a_result_column_is_not_an_empty_output() {
        let body = serde_json::json!({
            "result": {"content": [{"other": "x"}]}
        });
        assert_eq!(
            captured_output(&body),
            CapturedOutput::Unreadable(UnreadableOutput::NoResultColumn)
        );
    }

    /// A non-string `result` must not be defaulted to `""` either. Atelier is not known to produce
    /// one, which is exactly why nothing would notice if this silently read as no output.
    #[test]
    fn a_non_string_result_column_is_not_an_empty_output() {
        for value in [
            serde_json::json!(0),
            serde_json::json!(null),
            serde_json::json!({"nested": true}),
        ] {
            let body = serde_json::json!({"result": {"content": [{"result": value}]}});
            assert_eq!(
                captured_output(&body),
                CapturedOutput::Unreadable(UnreadableOutput::NotAString),
                "a {body} must not read as an empty output"
            );
        }
    }

    /// The transport decode travels with the shape it decodes. `build_exec_class` encodes newlines
    /// as `$C(1)`; moving the read without the decode would return one line with control
    /// characters in it, and every assertion above would still pass.
    #[test]
    fn the_transport_newline_encoding_is_decoded() {
        let body = serde_json::json!({
            "result": {"content": [{"result": "first\u{1}second\u{1}"}]}
        });
        assert_eq!(
            captured_output(&body),
            CapturedOutput::Wrote("first\nsecond\n".to_string())
        );
    }

    /// Each unreadable shape says which shape it was, and no two say the same thing — otherwise
    /// the kind is decoration and the caller is back to one undifferentiated failure.
    #[test]
    fn every_unreadable_shape_names_itself_distinctly() {
        let kinds = [
            UnreadableOutput::NoRow,
            UnreadableOutput::NoResultColumn,
            UnreadableOutput::NotAString,
        ];
        let whys: Vec<&str> = kinds.iter().map(|k| k.why()).collect();
        let mut unique = whys.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(
            unique.len(),
            kinds.len(),
            "three kinds must give three distinct clauses, got {whys:?}"
        );
        for why in &whys {
            assert!(!why.is_empty(), "an empty clause explains nothing");
        }
    }
}

/// #465: what a DELETE reply means.
///
/// The response shapes below are the ones that decide whether a scratch class is gone, and two of
/// them are refusals that arrive looking like success. The table the arms were written against:
///
/// | reply                                   | means              |
/// |-----------------------------------------|--------------------|
/// | 200, `status.errors: []`                | deleted            |
/// | 200, `status.errors: [ERROR #5845 …]`   | refused — locked   |
/// | 404                                     | already absent     |
/// | 500                                     | unknown            |
///
/// The first and the second differ only in the body, which is exactly why reading the HTTP status
/// alone is not enough — and why the old code, which read neither, called all four of them done.
#[cfg(test)]
mod delete_outcome_tests {
    use super::{delete_outcome, DeleteOutcome};
    use reqwest::StatusCode;

    /// A locked or checked-out document, as Atelier actually refuses it.
    fn locked() -> String {
        serde_json::json!({
            "status": {"errors": [{
                "error": "ERROR #5845: Element 'IrisDevTmp.Run1.CLS' is checked out or locked",
                "code": 5845
            }], "summary": "ERROR #5845"},
            "result": {}
        })
        .to_string()
    }

    #[test]
    fn a_clean_200_is_gone() {
        let body = serde_json::json!({"status": {"errors": []}, "result": {}}).to_string();
        assert_eq!(delete_outcome(StatusCode::OK, &body), DeleteOutcome::Gone);
    }

    /// The control for the arm above: an EMPTY errors array must not read as a refusal, or every
    /// successful delete would be retried forever.
    #[test]
    fn an_empty_errors_array_is_not_a_refusal() {
        let body = serde_json::json!({"status": {"errors": []}}).to_string();
        assert!(delete_outcome(StatusCode::OK, &body).is_gone());
    }

    /// Absent is the outcome the delete wanted, so a 404 is success by another route. This is
    /// tested before `is_success`, and that ORDER is the assertion: a 404 is not a 2xx.
    #[test]
    fn a_404_is_gone_because_absent_is_the_goal() {
        assert_eq!(
            delete_outcome(StatusCode::NOT_FOUND, ""),
            DeleteOutcome::Gone
        );
    }

    #[test]
    fn a_500_is_an_http_error_not_a_clean_up() {
        assert_eq!(
            delete_outcome(StatusCode::INTERNAL_SERVER_ERROR, ""),
            DeleteOutcome::HttpError(500)
        );
    }

    /// The shape an HTTP-status-only fix still gets wrong.
    #[test]
    fn a_200_carrying_status_errors_is_a_refusal() {
        match delete_outcome(StatusCode::OK, &locked()) {
            DeleteOutcome::Refused(e) => assert!(
                e.contains("5845") && e.contains("locked"),
                "the refusal must carry IRIS's own words, got {e:?}"
            ),
            other => panic!("a 200 with status.errors is a refusal, got {other:?}"),
        }
    }

    /// Documents a deliberate parity with the sibling at `tools/doc.rs:2080`, which also treats an
    /// unparseable 200 as success. Written down because it is the one shape where this function
    /// chooses NOT to invent a third state.
    #[test]
    fn a_200_whose_body_is_not_json_is_gone_like_the_sibling() {
        assert!(delete_outcome(StatusCode::OK, "<html>nope</html>").is_gone());
    }

    /// Only `Gone` may disarm the guard. If this ever widens, a refused delete starts reading as a
    /// completed one again — the whole defect.
    #[test]
    fn only_gone_counts_as_gone() {
        assert!(DeleteOutcome::Gone.is_gone());
        assert!(!DeleteOutcome::Refused("x".into()).is_gone());
        assert!(!DeleteOutcome::HttpError(500).is_gone());
    }

    /// Three outcomes, three distinct log lines. A shared or defaulted string would make a
    /// refusal unreadable in a log, which is the only place a dropped guard reports anything.
    #[test]
    fn every_outcome_names_itself_distinctly() {
        let whys = [
            DeleteOutcome::Gone.why(),
            DeleteOutcome::Refused("locked".into()).why(),
            DeleteOutcome::HttpError(403).why(),
        ];
        let unique: std::collections::BTreeSet<&str> = whys.iter().map(|s| s.as_str()).collect();
        assert_eq!(unique.len(), whys.len(), "why() strings collide: {whys:?}");
        assert!(whys[1].contains("locked"), "the refusal must quote IRIS");
        assert!(
            whys[2].contains("403"),
            "the http error must name the status"
        );
    }
}

#[cfg(test)]
mod tls_resolver_tests {
    /// #501: no production client decides certificate checking for itself. The discovery probes
    /// hard-coded `danger_accept_invalid_certs(true)`, so `IRIS_TLS_VERIFY` reached some clients and
    /// not others.
    #[test]
    fn tls_resolver_is_the_only_switch() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        let mut scanned = 0usize;
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("readable src") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                scanned += 1;
                let text = std::fs::read_to_string(&path).expect("readable file");
                // Production code only: everything before the first test module.
                let prod = text.split("#[cfg(test)]").next().unwrap_or_default();
                if prod.contains("danger_accept_invalid_certs(true)") {
                    offenders.push(path.display().to_string());
                }
            }
        }
        assert!(
            scanned > 20,
            "control: the walk read the source tree ({scanned} files)"
        );
        assert!(
            offenders.is_empty(),
            "these build a client that ignores IRIS_TLS_VERIFY/IRIS_INSECURE: {offenders:?}"
        );
    }

    /// #500: reqwest trusts the OS store as well as the bundled roots, so a gateway behind a
    /// corporate CA validates, and so does a minimal container without system certificates.
    #[test]
    fn reqwest_trusts_the_os_store_and_the_bundled_roots() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
        let text = std::fs::read_to_string(&manifest).expect("the workspace manifest");
        let line = text
            .lines()
            .find(|l| l.trim_start().starts_with("reqwest ="))
            .expect("control: the manifest declares reqwest");
        for feature in ["\"rustls-tls\"", "\"rustls-tls-native-roots\""] {
            assert!(line.contains(feature), "{feature} missing: {line}");
        }
    }
}

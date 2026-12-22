//! #619 / #622: `iris_test` runs the suite as an IRIS background job, and checks before it runs.
//!
//! **Why a job (#619).** The suite used to live inside ONE HTTP request: the generator's SqlProc
//! call that runs the code. On the classroom VMs something between the server and IRIS cut that
//! request at about 92 s whatever `timeout` said, so a red-phase `%UnitTest.TestProduction` (one
//! waiting for a reply from a router that does not exist yet) could never be waited for, only
//! abandoned with the production still running. Here the suite runs in a `JOB` started by a short
//! request, and every later request — poll, collect, stop — is short too. No request lives long
//! enough to be cut.
//!
//! **What happens on `timeout`** (the owner's choice, 2026-12-17): the job is terminated, the
//! production it started is stopped, the production that was running before is restored, and the
//! caller gets `TIMEOUT` with the last output lines and the newest event-log entries.
//!
//! **Before the run (#622).** `%UnitTest.TestProduction` stops whatever production is running in
//! the namespace and starts its own, so on a LIVE (or FAILOVER) instance it is refused outright,
//! and a production with testing off, or with a DISABLED item named `EnsLib.Testing.Service`, is
//! refused before the framework's ten-second start-up wait, because every `SendTestRequest` would
//! then fail. A production with no such item is not refused: `Ens.Director` adds it, enabled, when
//! a production with testing enabled starts (its `tAutoAdd` list, read on IRIS 2026.1), and only an
//! item configured under that name replaces the one it adds. Measured on 2026.1 (2026-12-21): a
//! TestProduction whose production has TestingEnabled and no service item sent its request and got
//! the reply; the same production with testing off failed with ErrBusinessDispatchNameNotRegistered.
//! Requiring the item had refused three agents' working tests in one campaign.
//!
//! The ObjectScript lives here as plain strings with `@NAME@` placeholders rather than `format!`,
//! so that its braces need no doubling and can be read as the ObjectScript they are.

use crate::iris::connection::IrisConnection;
use std::time::{Duration, Instant};

/// Where a job keeps its state. `^IRIS.Temp*` is mapped to IRISTEMP in every namespace: it is not
/// journaled and it is gone after a restart, which is exactly the lifetime of a running suite.
const STATE_GLOBAL: &str = "^IRIS.Temp.IrisDevTest";

/// The SQL that lists the compiled test classes under a package prefix. It is the SAME statement
/// the run code expands a prefix with (`build_class_test_run_code`), so the pre-run check looks at
/// exactly the classes the run will run.
pub const PREFIX_SQL: &str = "SELECT Name FROM %Dictionary.CompiledClass WHERE PrimarySuper LIKE '%UnitTest.TestCase%' AND Name NOT LIKE '\\%%' ESCAPE '\\' AND Name %STARTSWITH ? ORDER BY Name";

/// Every JSON a job SqlProc or the pre-run check returns starts with this. Atelier's
/// `/action/query` hands a string column that looks like JSON back as a parsed OBJECT (measured on
/// 2026.1), so a bare `{...}` would arrive as something other than the string it was; the marker
/// keeps the value a string, and its absence says the reply is not ours.
pub const MARK: &str = "iid:";

/// The JSON after [`MARK`], or why the reply is not one.
pub fn marked_json(raw: &str) -> Result<serde_json::Value, String> {
    let t = raw.trim();
    let Some(json) = t.strip_prefix(MARK) else {
        return Err(format!(
            "the reply does not start with the marker it is written with: {}",
            t.chars().take(300).collect::<String>()
        ));
    };
    serde_json::from_str(json).map_err(|e| {
        format!(
            "the reply is not the JSON it is written as ({e}): {}",
            json.chars().take(300).collect::<String>()
        )
    })
}

// ── the pre-run check ───────────────────────────────────────────────────────────────────────────

/// ObjectScript that WRITES one JSON object describing what the run is about to touch:
/// `mode` (`$SYSTEM.Version.SystemMode()`, upper-cased), `classes_known` (false for a directory
/// pattern, whose classes are loaded from disk by the run itself), `productions` (one entry per
/// `%UnitTest.TestProduction` class in the run) and `prior` (the production running now, in an
/// interoperability namespace).
///
/// The production definition is read from its XData through `%XML.Reader`, which builds an
/// UNSAVED `Ens.Config.Production`: nothing is written to the configuration tables.
///
/// It also deletes a job class left behind by a server that ended mid-run (its watchdog stopped
/// the run and cleared the state, but only the server deletes the class): one with no state and
/// unchanged for over 60 s, so a run another session is just starting is never touched.
pub fn preflight_code(pattern_expr: Option<&str>) -> String {
    let classes = match pattern_expr {
        Some(expr) => PREFLIGHT_CLASSES.replace("@PATTERN@", expr),
        None => "do tOut.%Set(\"classes_known\",0,\"boolean\")".to_string(),
    };
    PREFLIGHT_TEMPLATE
        .replace("@CLASSES@", &classes)
        .replace("@PREFIX_SQL@", &PREFIX_SQL.replace('"', "\"\""))
}

const PREFLIGHT_TEMPLATE: &str = r#"set tOut={}
set tOut.mode=$zconvert($system.Version.SystemMode(),"U")
set tList=[]
@CLASSES@
set tN="" for { set tN=$order(tNames(tN)) quit:tN=""  set tC=##class(%Dictionary.CompiledClass).%OpenId(tN) if $isobject(tC)&&(tC.PrimarySuper["%UnitTest.TestProduction") { set tE={} set tE."test_class"=tN set tP=$parameter(tN,"PRODUCTION") set tE.production=tP if tP'="" { do tE.%Set("class_exists",##class(%Dictionary.CompiledClass).%ExistsId(tP),"boolean") set tXD=##class(%Dictionary.CompiledXData).%OpenId(tP_"||ProductionDefinition") if '$isobject(tXD) { set tE."read_error"="the class has no compiled ProductionDefinition XData" } else { set tRd=##class(%XML.Reader).%New() set tSC=tRd.OpenStream(tXD.Data) if $system.Status.IsError(tSC) { set tE."read_error"=$system.Status.GetErrorText(tSC) } else { do tRd.Correlate("Production","Ens.Config.Production") if 'tRd.Next(.tPO,.tSC) { set tE."read_error"=$select($system.Status.IsError(tSC):$system.Status.GetErrorText(tSC),1:"no <Production> element in the XData") } else { do tE.%Set("testing_enabled",''tPO.TestingEnabled,"boolean") set tE.service="absent" for tI=1:1:tPO.Items.Count() { set tIt=tPO.Items.GetAt(tI) if tIt.Name="EnsLib.Testing.Service" { set tE.service=$select(tIt.Enabled:"enabled",1:"disabled") } elseif tIt.ClassName="EnsLib.Testing.Service" { set tE."service_under_other_name"=tIt.Name } } } } } } do tList.%Push(tE) } }
set tOut.productions=tList
if ##class(%Dictionary.CompiledClass).%ExistsId("Ens.Director") { set tPN="",tPS="" set tSC=##class(Ens.Director).GetProductionStatus(.tPN,.tPS) set tOut.prior={"name":(tPN),"state":(tPS)} }
set tJ="IrisDevTmp.Job" for { set tJ=$order(^oddDEF(tJ)) quit:$extract(tJ,1,14)'="IrisDevTmp.Job"  set tTok=$extract(tJ,15,*) continue:$data(^IRIS.Temp.IrisDevTest(tTok))  set tD=##class(%Dictionary.ClassDefinition).%OpenId(tJ) continue:'$isobject(tD)  set tTC=tD.TimeChanged continue:tTC=""  if ((+$horolog-tTC)*86400+$piece($horolog,",",2)-$piece(tTC,",",2))>60 { do $system.OBJ.Delete(tJ,"-d") } }
write "iid:",tOut.%ToJSON()"#;

const PREFLIGHT_CLASSES: &str = r#"do tOut.%Set("classes_known",1,"boolean")
set tCls=@PATTERN@
set tCC=##class(%Dictionary.CompiledClass).%OpenId(tCls)
if $isobject(tCC)&&(tCC.PrimarySuper["%UnitTest.TestCase") { set tNames(tCls)="" } else { set tRS=##class(%SQL.Statement).%ExecDirect(,"@PREFIX_SQL@",tCls_".") while tRS.%Next() { set tNames(tRS.%Get("Name"))="" } }"#;

/// The production that was running before the run, as the pre-run check read it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prior {
    /// Empty when no production was running, or when the namespace is not an interoperability one
    /// (then `interop` is false and nothing is ever restored).
    pub name: String,
    pub state: String,
    pub interop: bool,
}

/// What the pre-run check decided.
#[derive(Debug, Clone, PartialEq)]
pub enum Preflight {
    /// Run. `notes` are checks that could not be made, reported rather than guessed.
    Go { prior: Prior, notes: Vec<String> },
    /// Do not run: `(error_code, message, extra)`.
    Refuse {
        code: RefuseCode,
        message: String,
        extra: serde_json::Value,
    },
}

/// Why the pre-run check refused. An enum rather than a string so the envelope below spells each
/// code as a literal in a `fail_with` call, where the remedy guard can see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefuseCode {
    SystemModeLive,
    TestingServiceMissing,
}

/// The refusal's envelope.
pub fn refusal(
    code: RefuseCode,
    message: &str,
    extra: serde_json::Value,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    match code {
        RefuseCode::SystemModeLive => {
            crate::tools::envelope::fail_with("SYSTEM_MODE_LIVE", message, extra)
        }
        RefuseCode::TestingServiceMissing => {
            crate::tools::envelope::fail_with("TESTING_SERVICE_MISSING", message, extra)
        }
    }
}

/// The pre-run verdict, from the JSON [`preflight_code`] writes.
///
/// `Err` is a reply that cannot be read as that JSON: the check could not be made, which is not
/// the same as a check that passed, so the caller does not run.
pub fn preflight_verdict(raw: &str) -> Result<Preflight, String> {
    let v = marked_json(raw).map_err(|e| format!("the pre-run check could not be read: {e}"))?;
    let Some(mode) = v["mode"].as_str() else {
        return Err(format!("the pre-run check's reply has no `mode`: {v}"));
    };
    let Some(productions) = v["productions"].as_array() else {
        return Err(format!(
            "the pre-run check's reply has no `productions`: {v}"
        ));
    };
    let classes_known = v["classes_known"].as_bool().unwrap_or(false);

    // #622, the owner's concern: never run a TestProduction against a live system. Deliberately no
    // way around it in this message — naming one hands an agent its own bypass.
    if mode == "LIVE" || mode == "FAILOVER" {
        let names: Vec<&str> = productions
            .iter()
            .filter_map(|e| e["test_class"].as_str())
            .collect();
        if !names.is_empty() || !classes_known {
            let message = if names.is_empty() {
                format!(
                    "No test was run: this instance's System Mode is {mode}, and a suite loaded \
                     from a directory cannot be shown to contain no %UnitTest.TestProduction \
                     class. A TestProduction stops the production running in the namespace and \
                     starts its own, so it is not run on a {mode} system. Run these tests on a \
                     development or test instance."
                )
            } else {
                format!(
                    "No test was run: this instance's System Mode is {mode}, and {} \
                     %UnitTest.TestProduction: it stops the production running in the namespace \
                     and starts its own, so it is not run on a {mode} system. Run it on a \
                     development or test instance.",
                    if names.len() == 1 {
                        format!("{} is a", names[0])
                    } else {
                        format!("{} are each a", names.join(", "))
                    }
                )
            };
            return Ok(Preflight::Refuse {
                code: RefuseCode::SystemModeLive,
                message,
                extra: serde_json::json!({
                    "system_mode": mode,
                    "test_production_classes": names,
                }),
            });
        }
    }

    let mut notes = Vec::new();
    for e in productions {
        let class = e["test_class"].as_str().unwrap_or("?");
        let production = e["production"].as_str().unwrap_or("");
        // An empty PRODUCTION parameter is NO_RUNNABLE_TESTS's to report, with its own cause.
        if production.is_empty() {
            continue;
        }
        if let Some(err) = e["read_error"].as_str() {
            notes.push(format!(
                "the Testing Service check for {class} was not made: production {production} \
                 could not be read ({err})"
            ));
            continue;
        }
        // No item named EnsLib.Testing.Service is fine (see the module doc): IRIS adds one.
        let cause = if e["class_exists"].as_bool() == Some(false) {
            Some("PRODUCTION_CLASS_MISSING")
        } else if e["service"].as_str() == Some("disabled") {
            Some("SERVICE_DISABLED")
        } else if e["testing_enabled"].as_bool() == Some(false) {
            Some("TESTING_DISABLED")
        } else {
            None
        };
        let Some(cause) = cause else { continue };
        let what = match cause {
            "PRODUCTION_CLASS_MISSING" => format!(
                "its PRODUCTION parameter names {production}, which is not a compiled class in \
                 this namespace"
            ),
            "SERVICE_DISABLED" => format!(
                "production {production}'s item named EnsLib.Testing.Service is disabled, and a \
                 configured item replaces the one IRIS would add, so every SendTestRequest fails"
            ),
            _ => format!(
                "production {production} does not have testing enabled (TestingEnabled), so \
                 every SendTestRequest is refused"
            ),
        };
        return Ok(Preflight::Refuse {
            code: RefuseCode::TestingServiceMissing,
            message: format!("No test was run: {class} is a %UnitTest.TestProduction, and {what}."),
            extra: serde_json::json!({
                "cause": cause,
                "test_class": class,
                "production": production,
                "hint": format!(
                    "Fix the production class {production}, compile it, and run the test again: \
                     the <Production> element needs TestingEnabled=\"true\". An item named \
                     EnsLib.Testing.Service is not needed (IRIS adds it when the production \
                     starts); if the production has one, it must be enabled, or remove it."
                ),
            }),
        });
    }

    let prior = match v.get("prior") {
        Some(p) if p.is_object() => Prior {
            name: p["name"].as_str().unwrap_or("").to_string(),
            state: match &p["state"] {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                _ => String::new(),
            },
            interop: true,
        },
        _ => Prior::default(),
    };
    Ok(Preflight::Go { prior, notes })
}

// ── putting the production back ─────────────────────────────────────────────────────────────────

/// ObjectScript statements that put back the production that was running before the run, and
/// leave the report as a JSON string in `tR`.
///
/// "Up" is any state but Stopped (2) with a name. If one was up and it is no longer the one that
/// is up, whatever is up is stopped (forced, as the framework itself does) and the prior one is
/// started. If none was up and one is up now — the test's own production, left running by a
/// TestProduction whose hook aborted, measured on 2026.1 — it is stopped.
pub fn restore_body(prior: &Prior) -> String {
    RESTORE_TEMPLATE
        .replace("@WASN@", &crate::objectscript::os_str_expr(&prior.name))
        .replace("@WASS@", &crate::objectscript::os_str_expr(&prior.state))
        .replace("@INTEROP@", if prior.interop { "1" } else { "0" })
}

const RESTORE_TEMPLATE: &str = r#"set tR={}
if '@INTEROP@||'##class(%Dictionary.CompiledClass).%ExistsId("Ens.Director") { set tR.action="none" } else { set tWasN=@WASN@,tWasS=+@WASS@,tNowN="",tNowS="" set tSC=##class(Ens.Director).GetProductionStatus(.tNowN,.tNowS) set tR.before={"name":(tWasN),"state":(tWasS)} set tR."after_run"={"name":(tNowN),"state":(tNowS)} set tWasUp=(tWasN'="")&&(tWasS'=2),tNowUp=(tNowN'="")&&(tNowS'=2),tErr="" if tWasUp&&tNowUp&&(tNowN=tWasN) { set tR.action="none" } elseif tWasUp { if tNowUp { set tSC=##class(Ens.Director).StopProduction(10,1) if $system.Status.IsError(tSC) { set tErr="could not stop "_tNowN_": "_$system.Status.GetErrorText(tSC) } } if tErr="" { set tSC=##class(Ens.Director).StartProduction(tWasN) if $system.Status.IsError(tSC) { set tErr="could not start "_tWasN_": "_$system.Status.GetErrorText(tSC) } } set tR.action=$select(tNowUp:"stopped "_tNowN_", started "_tWasN,1:"started "_tWasN) } elseif tNowUp { set tSC=##class(Ens.Director).StopProduction(10,1) if $system.Status.IsError(tSC) { set tErr="could not stop "_tNowN_": "_$system.Status.GetErrorText(tSC) } set tR.action="stopped "_tNowN } else { set tR.action="none" } do tR.%Set("ok",tErr="","boolean") if tErr'="" { set tR.error=tErr } }
set tR="iid:"_tR.%ToJSON()"#;

/// The restore report, ready for the result, or `None` when nothing was done and nothing failed.
/// A report that cannot be read is returned as-is under `unreadable`, never dropped: a silent
/// `None` there would read as "nothing to put back".
pub fn restore_field(raw: &str) -> Option<serde_json::Value> {
    if raw.trim().is_empty() {
        return None;
    }
    match marked_json(raw) {
        Ok(v) if v["action"] == "none" && v.get("error").is_none() => None,
        Ok(v) => Some(v),
        Err(_) => Some(serde_json::json!({ "ok": false, "unreadable": raw.trim() })),
    }
}

// ── the job class ───────────────────────────────────────────────────────────────────────────────

/// The scratch class a job run is built from: the suite's code in `RunUser`, run by `Main` in the
/// background with the generator's own capture (UTF-8 both ends, the `$ZERROR` net and the moved
/// device check — see `build_exec_class`), and four SqlProcs the server drives it with.
pub fn job_class(class_name: &str, token: &str, run_code: &str, prior: &Prior) -> String {
    let body: String = run_code
        .lines()
        .map(|l| format!("  {l}\n"))
        .collect::<String>();
    let restore: String = restore_body(prior)
        .lines()
        .map(|l| format!("  {l}\n"))
        .collect::<String>();
    JOB_CLASS_TEMPLATE
        .replace("@CLASS@", class_name)
        .replace("@GLOBAL@", &format!("{STATE_GLOBAL}(\"{token}\")"))
        // RESTORE before RUNUSER, so nothing in the suite's code is ever read as a placeholder.
        .replace("@RESTORE@\n", &restore)
        .replace("@RUNUSER@\n", &body)
}

const JOB_CLASS_TEMPLATE: &str = r#"Include %occInclude

/// iris-interop-dev: one iris_test run as a background job (#619). Deleted when the run ends.
Class @CLASS@ [ Final ]
{

ClassMethod RunUser()
{
@RUNUSER@
}

ClassMethod G() As %String
{
  Quit $Name(@GLOBAL@)
}

ClassMethod Restore() As %String
{
@RESTORE@
  Quit tR
}

ClassMethod Main()
{
  Set g = ..G()
  Set @g@("pid") = $Job
  Set tmpfile = $Get(@g@("file"))
  Open tmpfile:("WNS":/IOT="UTF8"):5
  If '$Test {
    Set @g@("nocapture") = 1
  } Else {
    Use tmpfile
    Set devio = tmpfile
    Try {
      Do ..RunUser()
      Set devio = $IO
    } Catch ex {
      Set devio = $IO
      Use tmpfile
      Write "ERROR: ",ex.DisplayString(),!
    }
    Use tmpfile
    Write !
    Set @g@("ze") = $ZError, @g@("devio") = devio
    Close tmpfile
  }
  Try {
    Set @g@("restore") = ..Restore()
  } Catch ex2 {
    Set o = {"ok":false}
    Set o.error = ex2.DisplayString()
    Set @g@("restore") = "iid:"_o.%ToJSON()
  }
  Set @g@("state") = "done"
}

ClassMethod Start(timeout As %Integer) As %String [ SqlProc ]
{
  Set g = ..G()
  Kill @g
  Set @g@("file") = ##class(%Library.File).TempFilename("txt")
  Set @g@("log0") = $Order(^Ens.Util.LogD(""),-1)
  Set @g@("deadline") = $ZHorolog + timeout + 15
  Set @g@("state") = "running"
  Job ##class(@CLASS@).Main()::10
  If '$Test {
    Set @g@("state") = "nojob"
    Quit "NOJOB"
  }
  Set @g@("pid") = $ZChild
  Job ##class(@CLASS@).Watch()::10
  Set:$Test @g@("wpid") = $ZChild
  Quit @g@("pid")
}

/// The run's own deadline, kept in IRIS: if the server that started the run is gone at timeout
/// + 15 s (its process ended, so nobody will call Stop), this ends the run and puts the production
/// back. A server that is alive stops the run at timeout, and this then quits.
ClassMethod Watch()
{
  Set g = ..G()
  Set deadline = $Get(@g@("deadline"))
  For {
    Hang 0.2
    Quit:$Get(@g@("state"))'="running"
    Quit:$ZHorolog>deadline
  }
  If $Get(@g@("state")) = "running" {
    Set pid = $Get(@g@("pid"))
    If (pid '= ""), $Data(^$Job(pid)) {
      Do $SYSTEM.Process.Terminate(pid)
      For i=1:1:50 { Quit:'$Data(^$Job(pid))  Hang 0.1 }
    }
    Try { Do ..Restore() } Catch { }
    Set f = $Get(@g@("file"))
    Do:f'="" ##class(%Library.File).Delete(f)
    Kill @g
  }
}

/// Clear the state and wait for the watchdog to see it, so the class is not deleted under it.
ClassMethod Finish(g As %String)
{
  Set wpid = $Get(@g@("wpid"))
  Kill @g
  If wpid '= "" { For i=1:1:20 { Quit:'$Data(^$Job(wpid))  Hang 0.1 } }
}

ClassMethod Poll() As %String [ SqlProc ]
{
  Set g = ..G()
  Set st = $Get(@g@("state"),"missing")
  If st = "running" {
    Set pid = $Get(@g@("pid"))
    If (pid '= ""), '$Data(^$Job(pid)) {
      Set st = $Get(@g@("state"),"missing")
      Set:st="running" st = "died"
    }
  }
  Quit st
}

ClassMethod Collect() As %String [ SqlProc ]
{
  Set g = ..G()
  Set state = $Get(@g@("state"))
  Set tmpfile = $Get(@g@("file")), ze = $Get(@g@("ze")), devio = $Get(@g@("devio"),tmpfile)
  Set restore = $Get(@g@("restore"))
  If state '= "done" {
    Try {
      Set restore = ..Restore()
    } Catch ex {
      Set o = {"ok":false}
      Set o.error = ex.DisplayString()
      Set restore = "iid:"_o.%ToJSON()
    }
  }
  Set out = ""
  If $Get(@g@("nocapture")) {
    Set out = "ERROR: output capture unavailable"_$Char(10)
  } ElseIf (tmpfile '= "") && ##class(%Library.File).Exists(tmpfile) {
    Set stream = ##class(%Stream.FileCharacter).%New()
    Set stream.TranslateTable = "UTF8"
    Set sc = stream.LinkToFile(tmpfile)
    If $SYSTEM.Status.IsOK(sc) {
      While 'stream.AtEnd { Set out = out _ stream.ReadLine() _ $Char(10) }
    }
    Kill stream
    Do ##class(%Library.File).Delete(tmpfile)
  }
  If (out="") && (ze'="") && (ze'=",") { Set out = "ERROR($ZERROR): "_ze_$Char(10) }
  If (state = "done") && ($ZConvert(devio,"L") '= $ZConvert(tmpfile,"L")) { Set out = "ERROR($DEVICE): output capture lost - the code left the current device on "_devio_" instead of the capture file, so anything written after the switch was discarded"_$Char(10)_out }
  Set r = {}
  Set r.output = out
  Set r.restore = restore
  Set r.state = state
  Do ..Finish(g)
  Quit "iid:"_r.%ToJSON()
}

ClassMethod Stop() As %String [ SqlProc ]
{
  Set g = ..G()
  Set r = {}
  Set pid = $Get(@g@("pid"))
  Set r.pid = pid
  If (pid '= ""), $Data(^$Job(pid)) {
    Do $SYSTEM.Process.Terminate(pid)
    For i=1:1:50 { Quit:'$Data(^$Job(pid))  Hang 0.1 }
  }
  Do r.%Set("still_running", (pid'="") && ($Data(^$Job(pid))>0), "boolean")
  Set tmpfile = $Get(@g@("file")), n = 0
  If (tmpfile '= "") && ##class(%Library.File).Exists(tmpfile) {
    Set stream = ##class(%Stream.FileCharacter).%New()
    Set stream.TranslateTable = "UTF8"
    If $SYSTEM.Status.IsOK(stream.LinkToFile(tmpfile)) {
      While 'stream.AtEnd { Set n = n + 1, line(n) = stream.ReadLine() }
    }
    Kill stream
    Do ##class(%Library.File).Delete(tmpfile)
  }
  Set tail = []
  For i=$Select(n>30:n-29,1:1):1:n { Do tail.%Push(line(i)) }
  Set r."output_tail" = tail
  Set ev = [], log0 = +$Get(@g@("log0")), id = ""
  If ##class(%Dictionary.CompiledClass).%ExistsId("Ens.Util.Log") {
    For k=1:1:15 {
      Set id = $Order(^Ens.Util.LogD(id),-1)
      Quit:id=""
      Quit:id'>log0
      Set lg = ##class(Ens.Util.Log).%OpenId(id)
      Continue:'$IsObject(lg)
      Set e = {}
      Set e.id = id, e.time = lg.TimeLogged, e.type = ##class(Ens.Util.Log).TypeLogicalToDisplay(lg.Type), e."config_name" = lg.ConfigName, e.text = lg.Text
      Do ev.%Push(e)
    }
  }
  Set r.events = ev
  Try {
    Set r.restore = ..Restore()
  } Catch ex {
    Set o = {"ok":false}
    Set o.error = ex.DisplayString()
    Set r.restore = "iid:"_o.%ToJSON()
  }
  Do ..Finish(g)
  Quit "iid:"_r.%ToJSON()
}

}
"#;

// ── driving it ──────────────────────────────────────────────────────────────────────────────────

/// How a job run ended.
#[derive(Debug)]
pub enum JobEnd {
    /// The suite finished (or the job ended by itself): `output` is what the generator path would
    /// have returned for the same code.
    Finished {
        output: String,
        restore: Option<serde_json::Value>,
        /// The job ended without reaching the end of `Main` (a `HALT` in test code, or a process
        /// stopped from outside), so `output` is incomplete.
        ended_early: bool,
    },
    /// `timeout` ran out and the job was stopped: `report` is the `Stop()` reply (pid,
    /// still_running, output_tail, events, restore).
    TimedOut { report: serde_json::Value },
    /// `timeout` ran out and the job could NOT be stopped, or its state could no longer be read.
    /// The suite may still be running.
    Unstoppable { error: String },
}

/// Poll quickly at first, so a two-second suite still returns in about two seconds, and back off
/// for a long one.
pub fn poll_interval(elapsed: Duration) -> Duration {
    if elapsed < Duration::from_secs(5) {
        Duration::from_millis(300)
    } else if elapsed < Duration::from_secs(30) {
        Duration::from_secs(1)
    } else {
        Duration::from_secs(2)
    }
}

/// The SQL name of a scratch class's SqlProc: the package IS the schema (`IrisDevTmp`), and the
/// dots inside the class part become underscores.
fn proc_sql(class_name: &str, method: &str) -> String {
    let (pkg, cls) = class_name
        .split_once('.')
        .unwrap_or(("IrisDevTmp", class_name));
    let call = if method.contains('(') {
        method.to_string()
    } else {
        format!("{method}()")
    };
    format!("SELECT {pkg}.{}_{call} AS result", cls.replace('.', "_"))
}

/// Short requests only: each of them is answered in well under a second, so this is a bound on a
/// hung transport, not on the suite.
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// Run `run_code` as a background job and wait for it, up to `timeout`.
///
/// `Err` means the job was not started (PUT, compile or Start failed) or its result could not be
/// read after it finished. A transport failure on Start itself is followed by a `Stop()`, because a
/// lost reply does not mean the job did not start.
pub async fn run_as_job(
    iris: &IrisConnection,
    client: &reqwest::Client,
    namespace: &str,
    run_code: &str,
    prior: &Prior,
    timeout: Duration,
) -> anyhow::Result<JobEnd> {
    let token: String = uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(12)
        .collect();
    let class_name = format!("IrisDevTmp.Job{token}");
    let source = job_class(&class_name, &token, run_code, prior);
    let scratch = iris
        .put_scratch_class(&class_name, &source, namespace, client)
        .await?;

    let started = Instant::now();
    let start = iris
        .call_proc_once(
            &proc_sql(&class_name, &format!("Start({})", timeout.as_secs())),
            namespace,
            client,
            STEP_TIMEOUT,
        )
        .await;
    match start {
        Ok(pid) if pid.trim() == "NOJOB" => {
            iris.drop_scratch_class(scratch, namespace, client).await;
            anyhow::bail!(
                "IRIS could not start a background job for the suite (JOB did not start within \
                 10 s); no test was run"
            );
        }
        Ok(pid) => tracing::info!(pid = %pid.trim(), class = %class_name, "iris_test job started"),
        Err(e) => {
            // The reply was lost or refused; the job may exist all the same.
            let _ = iris
                .call_proc_once(
                    &proc_sql(&class_name, "Stop"),
                    namespace,
                    client,
                    STEP_TIMEOUT,
                )
                .await;
            iris.drop_scratch_class(scratch, namespace, client).await;
            return Err(e);
        }
    }

    let poll_sql = proc_sql(&class_name, "Poll");
    let mut ended_early = false;
    let mut last_poll_error: Option<String> = None;
    loop {
        if started.elapsed() >= timeout {
            break;
        }
        let wait = poll_interval(started.elapsed()).min(timeout.saturating_sub(started.elapsed()));
        tokio::time::sleep(wait).await;
        match iris.query(&poll_sql, vec![], namespace, client).await {
            Ok(body) => match crate::iris::connection::captured_output(&body) {
                crate::iris::connection::CapturedOutput::Wrote(s) => match s.trim() {
                    "running" => {
                        last_poll_error = None;
                        continue;
                    }
                    "done" => break,
                    "died" => {
                        ended_early = true;
                        break;
                    }
                    other => {
                        // "missing": the state global is gone (an IRIS restart clears IRISTEMP).
                        iris.drop_scratch_class(scratch, namespace, client).await;
                        return Ok(JobEnd::Unstoppable {
                            error: format!(
                                "the run's state in IRIS reads '{other}' after {}s, so whether \
                                 the suite is still running cannot be told",
                                started.elapsed().as_secs()
                            ),
                        });
                    }
                },
                crate::iris::connection::CapturedOutput::Unreadable(kind) => {
                    last_poll_error = Some(kind.why().to_string())
                }
            },
            // `query` has already retried a transient failure three times. Keep polling until the
            // deadline: the stop below is what decides whether the run is still out there.
            Err(e) => last_poll_error = Some(e.to_string()),
        }
    }

    if started.elapsed() >= timeout && !ended_early {
        // One last look, so a suite that finished in the final interval is not stopped.
        let finished = matches!(
            iris.query(&poll_sql, vec![], namespace, client).await.map(|b| crate::iris::connection::captured_output(&b)),
            Ok(crate::iris::connection::CapturedOutput::Wrote(ref s)) if s.trim() == "done" || s.trim() == "died"
        );
        if !finished {
            let stop = iris
                .call_proc_once(
                    &proc_sql(&class_name, "Stop"),
                    namespace,
                    client,
                    STEP_TIMEOUT,
                )
                .await;
            iris.drop_scratch_class(scratch, namespace, client).await;
            return Ok(match stop {
                Ok(raw) => match marked_json(&raw) {
                    Ok(report) if report["still_running"] == false => JobEnd::TimedOut { report },
                    Ok(report) => JobEnd::Unstoppable {
                        error: format!("the job did not end when it was told to stop: {}", report),
                    },
                    Err(why) => JobEnd::Unstoppable {
                        error: format!("the stop request's reply cannot be read: {why}"),
                    },
                },
                Err(e) => JobEnd::Unstoppable {
                    error: format!(
                        "the stop request failed ({e}){}",
                        last_poll_error
                            .map(|p| format!("; the last poll had failed too: {p}"))
                            .unwrap_or_default()
                    ),
                },
            });
        }
    }

    let collect = iris
        .call_proc_once(
            &proc_sql(&class_name, "Collect"),
            namespace,
            client,
            STEP_TIMEOUT,
        )
        .await;
    iris.drop_scratch_class(scratch, namespace, client).await;
    let raw = collect?;
    let v = marked_json(&raw)
        .map_err(|e| anyhow::anyhow!("the suite finished, but its result cannot be read: {e}"))?;
    let Some(output) = v["output"].as_str() else {
        anyhow::bail!("the suite finished, but its reply carries no output: {v}");
    };
    Ok(JobEnd::Finished {
        output: output.to_string(),
        restore: v["restore"].as_str().and_then(restore_field),
        ended_early: ended_early || v["state"] != "done",
    })
}

/// `iris_test`'s own TIMEOUT hint (#619 part 2). The shared one tells the caller to "use
/// iris_test", which is this tool, and to raise a default of 30, which is not this tool's.
pub const IRIS_TEST_TIMEOUT_HINT: &str =
    "The suite did not finish within `timeout` (this tool's default is 120 s; \
     OBJECTSCRIPT_TEST_TIMEOUT changes it). It was stopped and the production state put back, so \
     nothing is left running. Read `output_tail` and `events` before running it again: a \
     red-phase %UnitTest.TestProduction that waits for a reply from a router, rule or operation \
     that does not exist yet never completes, and a longer timeout will not change that. If the \
     suite is genuinely slow, run it again with a larger `timeout`.";

/// The hint for a TIMEOUT whose run could NOT be stopped: here, unlike above, it may still be
/// going.
pub const IRIS_TEST_UNSTOPPED_HINT: &str =
    "The suite did not finish within `timeout`, and it could not be stopped, so it may still be \
     running in IRIS, with its production. Check with iris_production(action=\"status\") and \
     iris_interop_query(what=\"logs\") before running it again: a second run would stop that \
     production and start its own. A red-phase %UnitTest.TestProduction that waits for a reply \
     from a router, rule or operation that does not exist yet never completes.";

/// The TIMEOUT envelope for a job that was stopped.
pub fn timed_out(
    timeout_s: u64,
    report: &serde_json::Value,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let mut extra = serde_json::json!({
        "hint": IRIS_TEST_TIMEOUT_HINT,
        "run_may_still_be_going": false,
        "stopped": true,
        "output_tail": report["output_tail"],
        "events": report["events"],
    });
    if let Some(r) = report["restore"].as_str().and_then(restore_field) {
        extra["production_restore"] = r;
    }
    crate::tools::envelope::fail_with(
        "TIMEOUT",
        &format!(
            "Test run did not finish within {timeout_s}s; it was stopped and no result was \
             recorded."
        ),
        extra,
    )
}

/// The TIMEOUT envelope for a job that could not be stopped.
pub fn unstoppable(
    timeout_s: u64,
    error: &str,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    crate::tools::envelope::fail_with(
        "TIMEOUT",
        &format!("Test run did not finish within {timeout_s}s: {error}"),
        serde_json::json!({
            // The shared sentence first: it is the text callers and tests already match on.
            // Only the generic TIMEOUT advice after it is replaced (#619 part 2).
            "hint": format!(
                "{} {IRIS_TEST_UNSTOPPED_HINT}",
                crate::iris::connection::RUN_MAY_STILL_BE_GOING_HINT
            ),
            "run_may_still_be_going": true,
        }),
    )
}

/// Add fields to a result's JSON text, keeping its success/error flag. Used for what is known only
/// after the result was built: the production restore and, for a caller that attached to a run
/// already going, the run it attached to.
pub fn with_fields(
    r: rmcp::model::CallToolResult,
    fields: &[(&str, serde_json::Value)],
) -> rmcp::model::CallToolResult {
    let is_error = r.is_error == Some(true);
    let Some(text) = r
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.clone())
    else {
        return r;
    };
    let Ok(serde_json::Value::Object(mut obj)) = serde_json::from_str::<serde_json::Value>(&text)
    else {
        return r;
    };
    for (k, v) in fields {
        obj.insert((*k).to_string(), v.clone());
    }
    let block = rmcp::model::ContentBlock::text(serde_json::Value::Object(obj).to_string());
    if is_error {
        rmcp::model::CallToolResult::error(vec![block])
    } else {
        rmcp::model::CallToolResult::success(vec![block])
    }
}

// ── runs a client gave up on ────────────────────────────────────────────────────────────────────

/// The runs this server process has going, and those it finished in the last
/// [`FINISHED_RETENTION`].
///
/// The run itself is a detached task, so a client that gives up — closes the call, or has its own
/// shorter deadline — does not orphan the job: the task still stops it at `timeout` and puts the
/// production back. A second `iris_test` for the same pattern and namespace while the first is
/// going waits for that run instead of starting another, which would stop the first one's
/// production; that answer carries `run_id`, and `run_id=` fetches a run's result by id.
#[derive(Default)]
pub struct RunRegistry {
    runs: std::collections::HashMap<String, RunSlot>,
}

pub type RunResult = Result<rmcp::model::CallToolResult, rmcp::ErrorData>;

struct RunSlot {
    namespace: String,
    pattern: String,
    started: Instant,
    finished: Option<Instant>,
    rx: tokio::sync::watch::Receiver<Option<RunResult>>,
}

/// How long a finished run's result can still be fetched by `run_id`.
pub const FINISHED_RETENTION: Duration = Duration::from_secs(15 * 60);

/// What [`RunRegistry::lookup`] found for a `run_id`.
pub enum Lookup {
    Going {
        rx: tokio::sync::watch::Receiver<Option<RunResult>>,
        started: Instant,
        pattern: String,
    },
    Unknown,
}

impl RunRegistry {
    fn prune(&mut self) {
        self.runs
            .retain(|_, s| s.finished.is_none_or(|f| f.elapsed() < FINISHED_RETENTION));
    }

    /// A run of this pattern in this namespace that has not finished yet.
    pub fn in_flight(
        &mut self,
        namespace: &str,
        pattern: &str,
    ) -> Option<(
        String,
        Instant,
        tokio::sync::watch::Receiver<Option<RunResult>>,
    )> {
        self.prune();
        self.runs
            .iter()
            .find(|(_, s)| {
                s.finished.is_none()
                    // A task that ended without sending (a panic) dropped its sender: not going.
                    && s.rx.has_changed().is_ok()
                    && s.namespace.eq_ignore_ascii_case(namespace)
                    && s.pattern == pattern
            })
            .map(|(id, s)| (id.clone(), s.started, s.rx.clone()))
    }

    pub fn register(
        &mut self,
        namespace: &str,
        pattern: &str,
    ) -> (String, tokio::sync::watch::Sender<Option<RunResult>>) {
        self.prune();
        let id = format!("run-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let (tx, rx) = tokio::sync::watch::channel(None);
        self.runs.insert(
            id.clone(),
            RunSlot {
                namespace: namespace.to_string(),
                pattern: pattern.to_string(),
                started: Instant::now(),
                finished: None,
                rx,
            },
        );
        (id, tx)
    }

    pub fn mark_finished(&mut self, id: &str) {
        if let Some(s) = self.runs.get_mut(id) {
            s.finished = Some(Instant::now());
        }
    }

    pub fn lookup(&mut self, id: &str) -> Lookup {
        self.prune();
        match self.runs.get(id) {
            Some(s) => Lookup::Going {
                rx: s.rx.clone(),
                started: s.started,
                pattern: s.pattern.clone(),
            },
            None => Lookup::Unknown,
        }
    }
}

/// Wait for a run's result. `None` only if the task that ran it ended without sending one, which
/// is a panic in that task.
pub async fn wait_for(
    mut rx: tokio::sync::watch::Receiver<Option<RunResult>>,
) -> Option<RunResult> {
    loop {
        if let Some(r) = rx.borrow().as_ref() {
            return Some(r.clone());
        }
        if rx.changed().await.is_err() {
            return rx.borrow().as_ref().cloned();
        }
    }
}

#[cfg(test)]
mod tests {
    // Unit tests for `test_job` (#619 / #622): the pre-run verdict, the restore report, the job
    // class text, and the run registry. The behaviour against IRIS is in the live tests
    // (`tests/iris_test_as_a_job_on_live_iris.rs`).

    use super::*;
    use serde_json::json;

    fn marked(v: serde_json::Value) -> String {
        format!("{MARK}{v}")
    }

    fn production(service: &str, testing: bool) -> serde_json::Value {
        json!({
            "test_class": "App.Test.Flow",
            "production": "App.Production",
            "class_exists": true,
            "testing_enabled": testing,
            "service": service,
        })
    }

    fn verdict(mode: &str, known: bool, productions: serde_json::Value) -> Preflight {
        preflight_verdict(&marked(json!({
            "mode": mode,
            "classes_known": known,
            "productions": productions,
            "prior": {"name": "App.Other", "state": 1},
        })))
        .expect("readable")
    }

    fn refused_code(p: &Preflight) -> Option<&'static str> {
        match p {
            Preflight::Refuse { code, .. } => Some(match code {
                RefuseCode::SystemModeLive => "SYSTEM_MODE_LIVE",
                RefuseCode::TestingServiceMissing => "TESTING_SERVICE_MISSING",
            }),
            Preflight::Go { .. } => None,
        }
    }

    // ── SYSTEM_MODE_LIVE ────────────────────────────────────────────────────────────────────────────

    #[test]
    fn a_test_production_is_refused_on_live_and_failover() {
        for mode in ["LIVE", "FAILOVER"] {
            let p = verdict(mode, true, json!([production("enabled", true)]));
            assert_eq!(refused_code(&p), Some("SYSTEM_MODE_LIVE"), "{mode}: {p:?}");
        }
    }

    #[test]
    fn a_test_production_runs_on_every_other_mode() {
        for mode in ["", "TEST", "DEVELOPMENT", "DEV ENVIRONMENT"] {
            let p = verdict(mode, true, json!([production("enabled", true)]));
            assert_eq!(refused_code(&p), None, "{mode:?}: {p:?}");
        }
    }

    /// The guard is about TestProduction: a plain TestCase suite on a LIVE instance is not its
    /// business (the write gate decides that).
    #[test]
    fn a_plain_test_case_runs_on_live() {
        let p = verdict("LIVE", true, json!([]));
        assert_eq!(refused_code(&p), None, "{p:?}");
    }

    /// A directory suite is loaded by the run itself, so its classes cannot be known beforehand.
    #[test]
    fn a_directory_suite_is_refused_on_live_because_it_cannot_be_shown_safe() {
        let p = verdict("LIVE", false, json!([]));
        assert_eq!(refused_code(&p), Some("SYSTEM_MODE_LIVE"), "{p:?}");
        let p = verdict("DEVELOPMENT", false, json!([]));
        assert_eq!(refused_code(&p), None, "{p:?}");
    }

    /// The owner's rule: the refusal names the mode it read and not how to change it, so an agent is
    /// not handed its own way around it.
    #[test]
    fn the_live_refusal_names_no_way_around_it() {
        for known in [true, false] {
            let p = verdict("LIVE", known, json!([production("enabled", true)]));
            let Preflight::Refuse { message, extra, .. } = p else {
                panic!("not refused")
            };
            let all = format!("{message} {extra}");
            assert!(all.contains("LIVE"), "{all}");
            for forbidden in [
                "ALLOW_PROD",
                "IRIS_",
                "SystemMode(",
                "System Mode to",
                "change the",
                "set the",
            ] {
                assert!(!all.contains(forbidden), "names `{forbidden}`: {all}");
            }
        }
    }

    // ── TESTING_SERVICE_MISSING ─────────────────────────────────────────────────────────────────────

    fn cause_of(p: &Preflight) -> Option<String> {
        match p {
            Preflight::Refuse {
                code: RefuseCode::TestingServiceMissing,
                extra,
                ..
            } => extra["cause"].as_str().map(String::from),
            _ => None,
        }
    }

    #[test]
    fn each_missing_part_is_named() {
        let cases = [
            (production("disabled", true), "SERVICE_DISABLED"),
            (production("enabled", false), "TESTING_DISABLED"),
            (
                json!({"test_class": "A.T", "production": "A.P", "class_exists": false}),
                "PRODUCTION_CLASS_MISSING",
            ),
        ];
        for (entry, cause) in cases {
            let p = verdict("", true, json!([entry]));
            assert_eq!(cause_of(&p).as_deref(), Some(cause), "{p:?}");
        }
    }

    #[test]
    fn a_complete_production_runs_and_keeps_the_prior_production() {
        let p = verdict("", true, json!([production("enabled", true)]));
        assert_eq!(
            p,
            Preflight::Go {
                prior: Prior {
                    name: "App.Other".into(),
                    state: "1".into(),
                    interop: true
                },
                notes: vec![]
            }
        );
    }

    /// No item named EnsLib.Testing.Service, testing on: IRIS adds the service when the production
    /// starts, so the run goes ahead (measured on 2026.1, see the module doc). Under another name
    /// too: IRIS adds the one it dispatches to by name.
    #[test]
    fn no_service_item_with_testing_on_runs() {
        for e in [production("absent", true), {
            let mut e = production("absent", true);
            e["service_under_other_name"] = json!("TestSvc");
            e
        }] {
            let p = verdict("", true, json!([e]));
            assert!(matches!(p, Preflight::Go { .. }), "{p:?}");
        }
        // Its control: the same production with testing off is refused.
        let p = verdict("", true, json!([production("absent", false)]));
        assert_eq!(cause_of(&p).as_deref(), Some("TESTING_DISABLED"), "{p:?}");
    }

    /// The fix is in the production class, and it does not ask for an item IRIS adds itself.
    #[test]
    fn the_refusal_carries_the_fix() {
        let Preflight::Refuse { extra, .. } =
            verdict("", true, json!([production("absent", false)]))
        else {
            panic!("not refused")
        };
        let hint = extra["hint"].as_str().unwrap();
        assert!(hint.contains(r#"TestingEnabled="true""#), "{hint}");
        assert!(
            !hint.contains(r#"<Item Name="EnsLib.Testing.Service""#),
            "{hint}"
        );
    }

    /// A production that could not be read is a check NOT made: reported, never taken as a pass or a
    /// refusal.
    #[test]
    fn an_unreadable_production_is_a_note_not_a_verdict() {
        let e = json!({"test_class": "A.T", "production": "A.P", "read_error": "no XData"});
        let p = verdict("", true, json!([e]));
        let Preflight::Go { notes, .. } = p else {
            panic!("refused: {p:?}")
        };
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].contains("not made") && notes[0].contains("no XData"),
            "{notes:?}"
        );
    }

    /// An empty PRODUCTION parameter is NO_RUNNABLE_TESTS's to report, with its own cause.
    #[test]
    fn an_empty_production_parameter_is_left_to_the_run() {
        let e = json!({"test_class": "A.T", "production": ""});
        assert_eq!(refused_code(&verdict("", true, json!([e]))), None);
    }

    #[test]
    fn a_reply_that_is_not_the_check_is_an_error_not_a_pass() {
        for raw in [
            "",
            "{\"mode\":\"\",\"productions\":[]}", // no marker
            "iid:not json",
            "iid:{\"productions\":[]}", // no mode
            "iid:{\"mode\":\"\"}",      // no productions
        ] {
            assert!(
                preflight_verdict(raw).is_err(),
                "{raw:?} was read as a verdict"
            );
        }
    }

    #[test]
    fn no_prior_in_a_non_interop_namespace() {
        let p = preflight_verdict(&marked(
            json!({"mode": "", "classes_known": true, "productions": []}),
        ))
        .unwrap();
        assert_eq!(
            p,
            Preflight::Go {
                prior: Prior::default(),
                notes: vec![]
            }
        );
    }

    // ── the restore ─────────────────────────────────────────────────────────────────────────────────

    #[test]
    fn nothing_to_put_back_is_no_field() {
        assert_eq!(restore_field(""), None);
        assert_eq!(
            restore_field(&marked(json!({"action": "none", "ok": true}))),
            None
        );
    }

    #[test]
    fn a_restore_that_did_something_or_failed_is_reported() {
        let did = restore_field(&marked(json!({"action": "stopped A.P", "ok": true}))).unwrap();
        assert_eq!(did["action"], "stopped A.P");
        let failed = restore_field(&marked(
            json!({"action": "none", "ok": false, "error": "x"}),
        ))
        .unwrap();
        assert_eq!(failed["error"], "x");
    }

    /// An unreadable report is kept, never dropped: `None` would read as "nothing to put back".
    #[test]
    fn an_unreadable_restore_report_is_kept() {
        let r = restore_field("garbage").unwrap();
        assert_eq!(r["ok"], false);
        assert_eq!(r["unreadable"], "garbage");
    }

    #[test]
    fn the_restore_code_carries_the_prior_production() {
        let code = restore_body(&Prior {
            name: "App.Other".into(),
            state: "1".into(),
            interop: true,
        });
        assert!(code.contains(r#"tWasN="App.Other""#), "{code}");
        assert!(code.contains(r#"tWasS=+"1""#), "{code}");
        assert!(code.contains("'1||"), "{code}");
        assert!(code.contains("StartProduction(tWasN)"), "{code}");
        assert!(code.contains("StopProduction(10,1)"), "{code}");
        assert!(!code.contains('@'), "a placeholder was left: {code}");
        let off = restore_body(&Prior::default());
        assert!(off.contains("'0||"), "{off}");
    }

    // ── the job class ───────────────────────────────────────────────────────────────────────────────

    #[test]
    fn the_job_class_holds_the_code_and_every_placeholder_is_filled() {
        let src = job_class(
            "IrisDevTmp.Jobabc",
            "abc",
            "do ##class(%UnitTest.Manager).RunTest(\"x\")\nwrite 1",
            &Prior::default(),
        );
        assert!(src.contains("Class IrisDevTmp.Jobabc [ Final ]"), "{src}");
        assert!(
            src.contains("  do ##class(%UnitTest.Manager).RunTest(\"x\")\n  write 1\n"),
            "{src}"
        );
        assert!(
            src.contains(r#"$Name(^IRIS.Temp.IrisDevTest("abc"))"#),
            "{src}"
        );
        assert!(
            src.contains("Job ##class(IrisDevTmp.Jobabc).Main()::10"),
            "{src}"
        );
        assert!(
            src.contains("Job ##class(IrisDevTmp.Jobabc).Watch()::10"),
            "{src}"
        );
        for placeholder in ["@CLASS@", "@GLOBAL@", "@RUNUSER@", "@RESTORE@", "@WAS"] {
            assert!(!src.contains(placeholder), "{placeholder} left in: {src}");
        }
        // Every SqlProc the server calls exists.
        for proc in ["Start(timeout", "Poll()", "Collect()", "Stop()"] {
            assert!(
                src.contains(&format!("ClassMethod {proc}")),
                "no {proc} in the class"
            );
        }
    }

    /// The suite's code is spliced in LAST, so text in it is never read as a placeholder.
    #[test]
    fn a_placeholder_in_the_suite_code_is_left_alone() {
        let src = job_class(
            "IrisDevTmp.Jobabc",
            "abc",
            "write \"@RESTORE@\"",
            &Prior::default(),
        );
        assert!(src.contains("write \"@RESTORE@\""), "{src}");
    }

    #[test]
    fn proc_calls_are_spelled_as_sql() {
        assert_eq!(
            proc_sql("IrisDevTmp.Jobabc", "Poll"),
            "SELECT IrisDevTmp.Jobabc_Poll() AS result"
        );
        assert_eq!(
            proc_sql("IrisDevTmp.Jobabc", "Start(120)"),
            "SELECT IrisDevTmp.Jobabc_Start(120) AS result"
        );
    }

    #[test]
    fn polling_starts_fast_and_backs_off() {
        assert!(poll_interval(Duration::from_secs(1)) < Duration::from_secs(1));
        assert_eq!(
            poll_interval(Duration::from_secs(10)),
            Duration::from_secs(1)
        );
        assert_eq!(
            poll_interval(Duration::from_secs(60)),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn the_marker_is_required() {
        assert_eq!(marked_json("iid:{\"a\":1}").unwrap(), json!({"a": 1}));
        assert_eq!(marked_json("  iid:{\"a\":1}\n").unwrap(), json!({"a": 1}));
        assert!(marked_json("{\"a\":1}").is_err());
        assert!(marked_json("iid:{").is_err());
    }

    // ── the TIMEOUT answers ─────────────────────────────────────────────────────────────────────────

    fn json_of(r: &rmcp::model::CallToolResult) -> serde_json::Value {
        let text = r.content[0].as_text().unwrap().text.clone();
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn a_stopped_run_says_it_was_stopped_and_carries_the_evidence() {
        let report = json!({
            "still_running": false,
            "output_tail": ["a", "b"],
            "events": [{"text": "Production 'X' stopped."}],
            "restore": format!("{MARK}{}", json!({"action": "stopped X", "ok": true})),
        });
        let r = timed_out(25, &report).unwrap();
        let v = json_of(&r);
        assert_eq!(v["error_code"], "TIMEOUT");
        assert_eq!(v["run_may_still_be_going"], false);
        assert_eq!(v["stopped"], true);
        assert_eq!(v["output_tail"], json!(["a", "b"]));
        assert_eq!(v["events"][0]["text"], "Production 'X' stopped.");
        assert_eq!(v["production_restore"]["action"], "stopped X");
        assert!(v["error"].as_str().unwrap().contains("25s"), "{v}");
    }

    /// #619 part 2: the old hint told iris_test to "use iris_test" and named a default of 30.
    #[test]
    fn iris_tests_own_timeout_hints_do_not_send_it_to_itself() {
        for hint in [IRIS_TEST_TIMEOUT_HINT, IRIS_TEST_UNSTOPPED_HINT] {
            assert!(!hint.contains("use iris_test"), "{hint}");
            assert!(!hint.contains("defaults to 30"), "{hint}");
            assert!(hint.contains("TestProduction"), "{hint}");
        }
        assert!(IRIS_TEST_TIMEOUT_HINT.contains("120"));
    }

    #[test]
    fn an_unstopped_run_says_it_may_still_be_going() {
        let v = json_of(&unstoppable(25, "the stop request failed").unwrap());
        assert_eq!(v["error_code"], "TIMEOUT");
        assert_eq!(v["run_may_still_be_going"], true);
        let hint = v["hint"].as_str().unwrap();
        assert!(hint.contains("STILL BE RUNNING"), "{hint}");
        assert!(hint.ends_with(IRIS_TEST_UNSTOPPED_HINT), "{hint}");
        assert!(!hint.contains("use iris_test"), "{hint}");
    }

    #[test]
    fn added_fields_keep_the_error_flag() {
        let err = crate::tools::envelope::fail("X", "m").unwrap();
        let out = with_fields(err, &[("run_id", json!("run-1"))]);
        assert_eq!(out.is_error, Some(true));
        assert_eq!(json_of(&out)["run_id"], "run-1");
        let ok = rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(
            "{\"a\":1}",
        )]);
        let out = with_fields(ok, &[("b", json!(2))]);
        assert_ne!(out.is_error, Some(true));
        assert_eq!(json_of(&out), json!({"a": 1, "b": 2}));
    }

    // ── the registry ────────────────────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn a_second_call_finds_the_run_going_and_then_its_result() {
        let mut reg = RunRegistry::default();
        let (id, tx) = reg.register("USER", "A.T");
        let (found, _, rx) = reg.in_flight("user", "A.T").expect("going");
        assert_eq!(found, id);
        assert!(
            reg.in_flight("USER", "A.Other").is_none(),
            "another pattern"
        );
        assert!(reg.in_flight("APP", "A.T").is_none(), "another namespace");

        tx.send(Some(crate::tools::envelope::fail("TIMEOUT", "m")))
            .unwrap();
        reg.mark_finished(&id);
        assert!(
            reg.in_flight("USER", "A.T").is_none(),
            "finished is not going"
        );
        let r = wait_for(rx).await.expect("a result").unwrap();
        assert_eq!(json_of(&r)["error_code"], "TIMEOUT");
        assert!(
            matches!(reg.lookup(&id), Lookup::Going { .. }),
            "kept after it ends"
        );
        assert!(matches!(reg.lookup("run-nope"), Lookup::Unknown));
    }

    /// A task that died without sending dropped its sender; that run is not going, or every later
    /// call would wait on it for ever.
    #[test]
    fn a_run_whose_task_died_is_not_going() {
        let mut reg = RunRegistry::default();
        let (_id, tx) = reg.register("USER", "A.T");
        drop(tx);
        assert!(reg.in_flight("USER", "A.T").is_none());
    }
}

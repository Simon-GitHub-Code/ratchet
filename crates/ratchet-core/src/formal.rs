use std::fmt;

mod audit;
mod kani_bfs;
mod lean;
mod manifest;
mod mirror_hash;
mod tla;
mod verdict;

#[allow(clippy::wildcard_imports)]
pub use audit::*;
#[allow(clippy::wildcard_imports)]
pub use kani_bfs::*;
#[allow(clippy::wildcard_imports)]
pub use lean::*;
#[allow(clippy::wildcard_imports)]
pub use manifest::*;
#[allow(clippy::wildcard_imports)]
pub use mirror_hash::*;
#[allow(clippy::wildcard_imports)]
pub use tla::*;
#[allow(clippy::wildcard_imports)]
pub use verdict::*;

pub const MANIFEST_PATH: &str = "formal/manifest.toml";
pub const MODEL_BITES_PATH: &str = "formal/model-bites.toml";
pub const CACHE_PATH: &str = ".ratchet/formal-cache.json";
pub const COMMON_CACHE_REL: &str = "ratchet/formal-cache.json";
pub const CACHE_VERSION: u64 = 2;
pub const DEFAULT_FORMAL_SEED: &str = "20261202";

const DEFAULT_LEAN_AXIOMS: [&str; 3] = ["propext", "Quot.sound", "Classical.choice"];
const PINNED_TLA_LINUX_X64_SHA256: &str =
    "89fb6d988160e40b8c14f45bf05f1502bdb145e4c446b86278a8262130dbe7b3";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormalError {
    InvalidBackend(String),
    AlreadyExists(String),
    InvalidManifest(String),
    InvalidSpec(String),
    InvalidExpr(String),
    InvalidTrace(String),
    Io(String),
}

impl fmt::Display for FormalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBackend(name) => write!(f, "unknown formal backend '{name}'"),
            Self::AlreadyExists(path) => {
                write!(f, "{path} already exists (use --force to overwrite)")
            }
            Self::InvalidManifest(msg) => write!(f, "invalid formal manifest: {msg}"),
            Self::InvalidSpec(msg) => write!(f, "invalid formal spec: {msg}"),
            Self::InvalidExpr(msg) => write!(f, "invalid expression: {msg}"),
            Self::InvalidTrace(msg) => write!(f, "invalid counterexample trace: {msg}"),
            Self::Io(msg) => write!(f, "formal I/O error: {msg}"),
        }
    }
}

impl std::error::Error for FormalError {}

impl From<std::io::Error> for FormalError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormalBackend {
    Tla,
    Quint,
    Lean,
    Kani,
    Aeneas,
    Bounded,
    Stateful,
    Dst,
}

impl FormalBackend {
    #[allow(clippy::missing_errors_doc)]
    pub fn parse(raw: &str) -> Result<Self, FormalError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tla" | "state-machine-spec" | "tla-spec" | "tlc" | "tla-rs" => Ok(Self::Tla),
            "quint" | "state-machine-json" => Ok(Self::Quint),
            "lean" | "lean4" | "theorem-proof" => Ok(Self::Lean),
            "kani" | "cargo-kani" => Ok(Self::Kani),
            "aeneas" | "charon-aeneas" => Ok(Self::Aeneas),
            "bounded" | "bounded-checker" => Ok(Self::Bounded),
            "stateful" | "stateful-model" => Ok(Self::Stateful),
            "dst" | "deterministic-sim" => Ok(Self::Dst),
            other => Err(FormalError::InvalidBackend(other.to_owned())),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tla => "tla",
            Self::Quint => "quint",
            Self::Lean => "lean",
            Self::Kani => "kani",
            Self::Aeneas => "aeneas",
            Self::Bounded => "bounded",
            Self::Stateful => "stateful",
            Self::Dst => "dst",
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::runner::{CommandExecutor, CommandOutput};

    use super::{
        AuditOptions, CheckOptions, DEFAULT_FORMAL_SEED, ExprValue, FormalBackend, FormalError,
        MANIFEST_PATH, MODEL_BITES_PATH, ProofVerdict, UnknownReason, compute_mirror_ast_hash,
        eval_expr, init_formal, load_manifest, parse_manifest, parse_model_bites, parse_tla_spec,
        parse_toml_spec, parse_trace_input, render_mermaid_statechart, render_regression_stub,
        resolve_formal_cache_path, run_bfs_model_check, run_bfs_model_check_with_bounds,
        run_formal_audit, run_formal_check, scan_proof_text, strip_lean_comments,
        write_first_trace,
    };

    struct StubExec {
        code: i32,
        stdout: String,
    }

    impl CommandExecutor for StubExec {
        fn run_shell(&self, _command: &str, _cwd: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: self.code,
                stdout: self.stdout.clone(),
                stderr: String::new(),
                duration_ms: 1,
            }
        }

        fn run_program(&self, _program: &str, _args: &[&str], cwd: &Path) -> CommandOutput {
            self.run_shell("", cwd)
        }
    }

    type DynamicHandler = Box<dyn Fn(&str, &[&str]) -> (i32, String, String)>;

    struct DynamicExec {
        handler: DynamicHandler,
        calls: RefCell<Vec<String>>,
    }

    impl DynamicExec {
        fn new(handler: impl Fn(&str, &[&str]) -> (i32, String, String) + 'static) -> Self {
            Self {
                handler: Box::new(handler),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl CommandExecutor for DynamicExec {
        fn run_shell(&self, command: &str, _cwd: &Path) -> CommandOutput {
            self.calls.borrow_mut().push(command.to_owned());
            let (exit_code, stdout, stderr) = (self.handler)(command, &[]);
            CommandOutput {
                exit_code,
                stdout,
                stderr,
                duration_ms: 1,
            }
        }

        fn run_program(&self, program: &str, args: &[&str], _cwd: &Path) -> CommandOutput {
            let joined = format!("{program} {}", args.join(" "));
            self.calls.borrow_mut().push(joined);
            let (exit_code, stdout, stderr) = (self.handler)(program, args);
            CommandOutput {
                exit_code,
                stdout,
                stderr,
                duration_ms: 1,
            }
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-formal-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn opts(
        dir: &Path,
        model: Option<&str>,
        prover: Option<&str>,
        no_cache: bool,
        prove_bite: bool,
    ) -> CheckOptions {
        CheckOptions {
            manifest: dir.join(MANIFEST_PATH),
            model_filter: model.map(str::to_owned),
            prover_cmd_override: prover.map(str::to_owned),
            seed: String::from(DEFAULT_FORMAL_SEED),
            no_cache,
            prove_bite,
            model_bites_only: false,
            allow_bounded: false,
        }
    }

    #[test]
    fn proof_verdict_lattice_and_unknown_reasons_cover_all_variants() {
        for reason in [
            UnknownReason::NoTrials,
            UnknownReason::AllRejected,
            UnknownReason::EmptyProperties,
            UnknownReason::IncompleteSpace,
            UnknownReason::DriftedReplay,
            UnknownReason::DriftedMirrors,
            UnknownReason::MissingCaller,
            UnknownReason::ForbiddenAxiom,
            UnknownReason::UnverifiedModel,
        ] {
            assert_eq!(UnknownReason::from_tag(reason.as_str()), Some(reason));
            assert_eq!(reason.to_string(), reason.as_str());
        }
        assert_eq!(UnknownReason::from_tag("bogus"), None);

        let proved = ProofVerdict::Proved {
            states: 10,
            depth: 3,
            detail: String::from("ok"),
        };
        let bounded = ProofVerdict::Bounded {
            states: 5,
            depth: 2,
            reason: String::from("MaxStates(5)"),
        };
        let sampled = ProofVerdict::Sampled {
            accepted: 8,
            rejected: 1,
            masked_bits: 16,
        };
        let empty_sampled = ProofVerdict::Sampled {
            accepted: 0,
            rejected: 2,
            masked_bits: 0,
        };
        let violated = ProofVerdict::Violated {
            invariant: String::from("inv"),
            detail: String::from("bad"),
            witness: String::from("w"),
        };
        let unknown = ProofVerdict::Unknown {
            reason: UnknownReason::NoTrials,
            detail: String::from("none"),
        };

        assert!(proved.is_admissible(false));
        assert!(proved.is_admissible_with_sampling(false));
        assert!(!bounded.is_admissible(false));
        assert!(bounded.is_admissible(true));
        assert!(bounded.is_admissible_with_sampling(true));
        assert!(!sampled.is_admissible(true));
        assert!(sampled.is_admissible_with_sampling(false));
        assert!(!empty_sampled.is_admissible_with_sampling(true));
        assert!(!violated.is_admissible(true));
        assert!(!violated.is_admissible_with_sampling(true));
        assert!(!unknown.is_admissible(true));
        assert!(!unknown.is_admissible_with_sampling(true));

        assert_eq!(proved.clone().meet(proved.clone()).status_str(), "proved");
        assert_eq!(proved.clone().meet(bounded.clone()).status_str(), "bounded");
        assert_eq!(
            bounded.clone().meet(bounded.clone()).status_str(),
            "bounded"
        );
        assert_eq!(
            bounded.clone().meet(sampled.clone()).status_str(),
            "sampled"
        );
        assert_eq!(
            sampled.clone().meet(sampled.clone()).status_str(),
            "sampled"
        );
        assert_eq!(
            sampled.clone().meet(unknown.clone()).status_str(),
            "unknown"
        );
        assert_eq!(
            unknown.clone().meet(violated.clone()).status_str(),
            "violated"
        );
        assert_eq!(
            violated.clone().meet(proved.clone()).status_str(),
            "violated"
        );

        for v in [&proved, &bounded, &sampled, &violated, &unknown] {
            let jv = v.to_json_value();
            assert_eq!(
                super::ProofVerdict::from_json_value(&jv),
                Some((*v).clone())
            );
        }
    }

    #[test]
    fn backend_parsing_and_error_formatting_cover_all_variants()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(FormalBackend::parse("tla")?, FormalBackend::Tla);
        assert_eq!(
            FormalBackend::parse("state-machine-spec")?,
            FormalBackend::Tla
        );
        assert_eq!(FormalBackend::parse("quint")?, FormalBackend::Quint);
        assert_eq!(FormalBackend::parse("lean")?, FormalBackend::Lean);
        assert_eq!(FormalBackend::parse("theorem-proof")?, FormalBackend::Lean);
        assert_eq!(FormalBackend::parse("kani")?, FormalBackend::Kani);
        assert_eq!(FormalBackend::parse("aeneas")?, FormalBackend::Aeneas);
        assert_eq!(FormalBackend::parse("bounded")?, FormalBackend::Bounded);
        assert_eq!(FormalBackend::parse("stateful")?, FormalBackend::Stateful);
        assert_eq!(FormalBackend::parse("dst")?, FormalBackend::Dst);
        assert_eq!(FormalBackend::Tla.as_str(), "tla");
        assert_eq!(FormalBackend::Quint.as_str(), "quint");
        assert_eq!(FormalBackend::Lean.as_str(), "lean");
        assert_eq!(FormalBackend::Kani.as_str(), "kani");
        assert_eq!(FormalBackend::Aeneas.as_str(), "aeneas");
        assert_eq!(FormalBackend::Bounded.as_str(), "bounded");
        assert_eq!(FormalBackend::Stateful.as_str(), "stateful");
        assert_eq!(FormalBackend::Dst.as_str(), "dst");
        assert!(matches!(
            FormalBackend::parse("bogus"),
            Err(FormalError::InvalidBackend(_))
        ));

        for err in [
            FormalError::InvalidBackend(String::from("a")),
            FormalError::AlreadyExists(String::from("b")),
            FormalError::InvalidManifest(String::from("c")),
            FormalError::InvalidSpec(String::from("d")),
            FormalError::InvalidExpr(String::from("e")),
            FormalError::InvalidTrace(String::from("f")),
            FormalError::Io(String::from("g")),
        ] {
            assert_ne!(err.to_string(), "");
        }
        Ok(())
    }

    #[test]
    fn expression_evaluator_handles_all_operators_and_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut env = BTreeMap::new();
        env.insert(String::from("x"), ExprValue::Int(6));
        env.insert(String::from("y"), ExprValue::Int(2));
        env.insert(String::from("flag"), ExprValue::Bool(true));
        env.insert(String::from("mode"), ExprValue::Str(String::from("ready")));

        assert_eq!(
            eval_expr("(x + y) * 2 - 4 / 2 + x % 4", &env)?,
            ExprValue::Int(16)
        );
        assert_eq!(eval_expr("-y", &env)?, ExprValue::Int(-2));
        assert_eq!(
            eval_expr("x > y && y < x && x >= 6 && y <= 2", &env)?,
            ExprValue::Bool(true)
        );
        assert_eq!(
            eval_expr("mode == \"ready\" /\\ mode /= \"bad\"", &env)?,
            ExprValue::Bool(true)
        );
        assert_eq!(
            eval_expr(
                "flag == TRUE \\/ !flag || ~false && not false and true or false",
                &env
            )
            .ok(),
            Some(ExprValue::Bool(true))
        );
        assert_eq!(ExprValue::Str(String::from("hi")).display_str(), "hi");
        assert_eq!(eval_expr("x != y", &env)?, ExprValue::Bool(true));

        for bad in [
            "",
            "x +",
            "(x + 1",
            "x 1",
            "\"unterminated",
            "99999999999999999999999999",
            "@",
            "unknown_var",
            "x / 0",
            "x % 0",
            "flag + 1",
            "x && true",
        ] {
            assert!(eval_expr(bad, &env).is_err(), "expected err for {bad}");
        }
        Ok(())
    }

    #[test]
    fn init_check_caching_and_prove_bite_work_across_backends()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("init-check");
        let exec = StubExec {
            code: 0,
            stdout: String::from("states=42 depth=3"),
        };

        assert!(init_formal(&dir, "tla", "  ", false).is_err());
        let report = init_formal(&dir, "tla", "mutex", false)?;
        assert!(report.format_text().contains("backend=tla"));
        assert!(report.to_json().contains("formal/mutex.toml"));
        assert!(matches!(
            init_formal(&dir, "tla", "mutex", false),
            Err(FormalError::AlreadyExists(_))
        ));
        fs::remove_file(dir.join(MANIFEST_PATH))?;
        assert!(matches!(
            init_formal(&dir, "tla", "mutex", false),
            Err(FormalError::AlreadyExists(_))
        ));
        let _ = init_formal(&dir, "tla", "mutex", true)?;

        let first = run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(first.passed);
        assert!(!first.results[0].cached);
        assert!(first.results[0].states_explored >= 4);
        assert!(first.format_text().contains("PASS"));
        assert!(first.to_json().contains("\"cached\":false"));

        let second = run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(second.passed);
        assert!(second.results[0].cached);
        assert!(second.format_text().contains("[cached]"));

        let bitten = run_formal_check(&dir, &opts(&dir, Some("mutex"), None, false, true), &exec)?;
        assert!(bitten.passed);
        assert_eq!(bitten.results[0].bite_verified, Some(true));
        assert!(
            run_formal_check(
                &dir,
                &opts(&dir, Some("missing"), None, false, false),
                &exec
            )
            .is_err()
        );

        let lean_dir = temp_dir("lean");
        let _ = init_formal(&lean_dir, "lean", "arith", false)?;
        let lean_ok =
            run_formal_check(&lean_dir, &opts(&lean_dir, None, None, false, true), &exec)?;
        assert!(lean_ok.passed);
        assert_eq!(lean_ok.results[0].bite_verified, Some(true));

        let kani_dir = temp_dir("kani");
        let _ = init_formal(&kani_dir, "kani", "parse_u8", false)?;
        let kani_exec = StubExec {
            code: 0,
            stdout: String::from(
                "Check 1: verify_parse_u8.cover.1\n - Status: SATISFIED\n** 1 of 1 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\n",
            ),
        };
        let kani_opts = opts(&kani_dir, None, None, false, true);
        let kani_ok = run_formal_check(&kani_dir, &kani_opts, &kani_exec)?;
        assert!(kani_ok.passed);
        assert_eq!(kani_ok.results[0].bite_verified, Some(true));

        let dst_dir = temp_dir("dst-backend");
        let _ = init_formal(&dst_dir, "dst", "sim", false)?;
        let dst_ok = run_formal_check(&dst_dir, &opts(&dst_dir, None, None, false, true), &exec)?;
        assert!(dst_ok.passed);
        assert_eq!(dst_ok.results[0].bite_verified, Some(true));
        let sim_path = dst_dir.join("formal/sim.toml");
        fs::write(&sim_path, "scenario = \"all\"\nseeds = 2\n")?;
        let dst_ok_default =
            run_formal_check(&dst_dir, &opts(&dst_dir, None, None, true, true), &exec)?;
        assert!(dst_ok_default.passed);
        assert_eq!(exec.run_program("x", &[], &dir).exit_code, 0);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&lean_dir);
        let _ = fs::remove_dir_all(&kani_dir);
        let _ = fs::remove_dir_all(&dst_dir);
        Ok(())
    }

    #[test]
    fn bfs_tla_proof_scanner_external_prover_and_trace_rendering()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("bfs-trace");
        let tla_text = "\
---- MODULE Counter ----
EXTENDS Naturals
VARIABLES n
\\* comment
LOCAL_HEADER
Init ==
  /\\ n = 0
Inc ==
  /\\ n < 3
  /\\ n' = n + 1
Next == Inc
InvSmall == n <= 1
====";
        let parsed_tla = parse_tla_spec(tla_text, 100)?;
        let res = run_bfs_model_check("counter", &parsed_tla, 1)?;
        assert!(!res.passed);
        assert_eq!(res.violated_invariant.as_deref(), Some("InvSmall"));
        let trace = res.trace.as_ref().ok_or("expected counterexample trace")?;
        let mermaid = render_mermaid_statechart(trace);
        assert!(mermaid.starts_with("stateDiagram-v2"));
        assert!(mermaid.contains("VIOLATES InvSmall"));
        let empty_trace = super::CounterexampleTrace {
            model: String::from("empty"),
            invariant: None,
            seed: None,
            steps: Vec::new(),
        };
        assert_eq!(render_mermaid_statechart(&empty_trace), "stateDiagram-v2\n");
        let py_stub = render_regression_stub(trace, "python");
        assert!(py_stub.contains("def test_formal_counterexample_counter"));
        let rs_stub = render_regression_stub(trace, "rust");
        assert!(rs_stub.contains("fn test_formal_counterexample_counter"));

        let parsed_back = parse_trace_input(&trace.to_json())?;
        assert_eq!(parsed_back.steps.len(), trace.steps.len());

        let tlc_out = "\
Error: Invariant Bounded is violated.
State 1: <Initial predicate>
/\\ x = 0
State 2: <Bump line 10>
/\\ x = 4
";
        let from_tlc = parse_trace_input(tlc_out)?;
        assert_eq!(from_tlc.invariant.as_deref(), Some("Bounded"));
        assert_eq!(from_tlc.steps.len(), 2);

        let quint_json = r#"{"states":[{"x":0},{"x":2}]}"#;
        let from_quint = parse_trace_input(quint_json)?;
        assert_eq!(from_quint.steps.len(), 2);
        assert_eq!(from_quint.steps[0].action, "Init");

        let non_obj_state = parse_trace_input(r#"{"steps":[{"action":"a","state":1}]}"#)?;
        assert_eq!(non_obj_state.steps[0].state.len(), 0);

        let seeded_raw = r#"{"model":"---","invariant":"inv","seed":7,"steps":[{"action":"a","state":{"k":"1"}}]}"#;
        let seeded = parse_trace_input(seeded_raw)?;
        assert!(render_regression_stub(&seeded, "python").contains("seed = 7"));
        assert!(render_regression_stub(&seeded, "python").contains("counterexample_model"));

        assert!(parse_trace_input("").is_err());
        assert!(parse_trace_input("{}").is_err());
        assert!(parse_trace_input(r#"{"steps":[]}"#).is_err());
        assert!(parse_trace_input("no states here").is_err());

        let init_viol_src =
            "[init]\nx = 5\nmode = \"bad\"\n[[invariant]]\nname = \"small\"\nexpr = \"x < 2\"\n";
        let init_viol = parse_toml_spec(init_viol_src, 10)?;
        assert!(!run_bfs_model_check("m", &init_viol, 1)?.passed);

        let min_fail_src = "[init]\nx = 0\n[[invariant]]\nname = \"ok\"\nexpr = \"x == 0\"\n";
        let min_fail = parse_toml_spec(min_fail_src, 10)?;
        let under = run_bfs_model_check("m", &min_fail, 5)?;
        assert!(!under.passed);
        assert_eq!(
            under.violated_invariant.as_deref(),
            Some("min_states_floor")
        );
        let depth_fail = run_bfs_model_check_with_bounds("m", &min_fail, 1, 2, None, false)?;
        assert!(!depth_fail.passed);
        assert_eq!(
            depth_fail.violated_invariant.as_deref(),
            Some("min_depth_floor")
        );

        let capped_src = "max_states = 2\n[init]\nx = 0\n[[action]]\nname = \"\"\nguard = \"true\"\nupdates = [\"x = x + 1\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"x >= 0\"\n";
        let capped = parse_toml_spec(capped_src, 2)?;
        let capped_out = run_bfs_model_check("m", &capped, 1)?;
        assert_eq!(capped_out.states_explored, 2);
        assert!(!capped_out.passed);
        assert!(matches!(capped_out.verdict, ProofVerdict::Bounded { .. }));
        let capped_allowed = run_bfs_model_check_with_bounds("m", &capped, 1, 0, None, true)?;
        assert!(capped_allowed.passed);
        let depth_capped = run_bfs_model_check_with_bounds("m", &capped, 1, 0, Some(0), false)?;
        assert!(!depth_capped.passed);
        assert!(matches!(depth_capped.verdict, ProofVerdict::Bounded { .. }));

        let nested_comment = "-- sorry in comment\n/- outer /- inner -/ still comment: sorry -/\nlet s := \"sorry \\\" admit\"\naxiom propext : Prop\n";
        assert!(!strip_lean_comments(nested_comment).contains("still comment"));
        assert_eq!(
            scan_proof_text(nested_comment, &[String::from("propext")]).len(),
            0
        );
        let proof_bad = "axiom unapproved : Prop\ntheorem t : True := by sorry\ntheorem u : True := by admit\ntheorem v : True := by native_decide\n";
        assert_eq!(scan_proof_text(proof_bad, &[]).len(), 4);

        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(dir.join("formal/c.tla"), tla_text);
        let _ = fs::write(
            dir.join("formal/ok.tla"),
            tla_text.replace("n <= 1", "n <= 3"),
        );
        let _ = fs::write(dir.join("formal/p.proof"), proof_bad);
        let _ = fs::write(dir.join("formal/p_ok.proof"), nested_comment);
        let _ = fs::write(
            dir.join("formal/dst_bad.toml"),
            "scenario = \"clock-skew-bug\"\nseeds = 2\ninject_bug = true\n",
        );
        let manifest_text = "version = 1\n\
             [[model]]\nname = \"tla_bad\"\nbackend = \"tla\"\nspec = \"formal/c.tla\"\n\
             [[model]]\nname = \"tla_ok\"\nbackend = \"tla\"\nspec = \"formal/ok.tla\"\nplanted_fault_spec = \"formal/ok.tla\"\n\
             [[model]]\nname = \"proof_bad\"\nbackend = \"lean\"\nspec = \"formal/p.proof\"\n\
             [[model]]\nname = \"proof_diff\"\nbackend = \"lean\"\nspec = \"formal/p_ok.proof\"\nallowed_axioms = [\"propext\"]\ndifferential_cmd = \"check-diff\"\n\
             [[model]]\nname = \"dst_bad\"\nbackend = \"dst\"\nspec = \"formal/dst_bad.toml\"\n";
        let _ = fs::write(dir.join(MANIFEST_PATH), manifest_text);

        let fail_exec = StubExec {
            code: 1,
            stdout: tlc_out.to_owned(),
        };
        let report = run_formal_check(&dir, &opts(&dir, None, None, true, true), &fail_exec)?;
        assert!(!report.passed);
        assert!(report.format_text().contains("stateDiagram-v2"));
        let trace_file = dir.join("out/trace.json");
        assert!(write_first_trace(&report, &trace_file)?);
        assert!(trace_file.is_file());

        let ok_exec = StubExec {
            code: 0,
            stdout: String::from("states=99 depth=4"),
        };
        let diff_cfg = opts(&dir, Some("proof_diff"), None, true, false);
        let ok_diff = run_formal_check(&dir, &diff_cfg, &ok_exec)?;
        assert!(ok_diff.passed);

        let ext_cfg = opts(&dir, Some("tla_ok"), Some("my-prover --fast"), true, false);
        let ext_ok = run_formal_check(&dir, &ext_cfg, &ok_exec)?;
        assert!(ext_ok.passed);
        assert_eq!(ext_ok.results[0].states_explored, 99);
        assert!(!write_first_trace(&ext_ok, &dir.join("out/none.json"))?);

        let ext_fail = run_formal_check(&dir, &ext_cfg, &fail_exec)?;
        assert!(!ext_fail.passed);
        assert!(ext_fail.results[0].trace.is_some());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn manifest_and_spec_validation_errors_are_covered() -> Result<(), Box<dyn std::error::Error>> {
        for bad_manifest in [
            "not = [",
            "version = 1\n",
            "model = []\n",
            "model = 1\n",
            "model = [1]\n",
            "[[model]]\nbackend = \"tla\"\nspec = \"a\"\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\nspec = \"a\"\nmirrors = \"bad\"\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\nspec = \"a\"\nmirrors = [1]\n",
            "[[model]]\nname = \"a\"\nbackend = \"tla\"\nspec = \"a\"\nnegative_mutation = 1\n",
        ] {
            assert!(
                parse_manifest(bad_manifest).is_err(),
                "expected err for {bad_manifest}"
            );
        }
        assert!(load_manifest(Path::new("/nonexistent/formal/manifest.toml")).is_err());

        for bad_bites in ["not = [", "model_bite = 1\n", "model_bite = [1]\n"] {
            assert!(parse_model_bites(bad_bites).is_err());
        }
        let bites_res = parse_model_bites(
            "[[model_bite]]\nmodel = \"m\"\nexpect_violation = \"Inv\"\nreplace = { old = \"a\", new = \"b\" }\n[[bite]]\nspec = \"formal/m.tla\"\nfind = \"x\"\nreplace = \"y\"\nexpect_violation = \"Inv2\"\n",
        );
        assert_eq!(bites_res?.len(), 2);

        for bad_toml in [
            "not = [",
            "max_states = 1\n",
            "[init]\nx = [1]\n",
            "action = [1]\n[init]\nx = 0\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n",
            "[init]\nx = 0\n[[action]]\nname = \"a\"\nupdates = [\"bad\"]\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n",
            "[init]\nx = 0\n[[action]]\nname = \"a\"\nupdates = [\" = 1\"]\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n",
            "invariant = [1]\n[init]\nx = 0\n",
            "[init]\nx = 0\n[[invariant]]\nname = \"i\"\nexpr = \"\"\n",
            "[init]\nx = 0\n",
        ] {
            assert!(
                parse_toml_spec(bad_toml, 10).is_err(),
                "expected err for {bad_toml}"
            );
        }
        for bad_tla in [
            "Next == A\n",
            "Init == x = 0\n",
            "Init == x = 0\nNext == Missing\n",
            "Init == x = 0\nA == x' = 1\nNext == A\n",
        ] {
            assert!(
                parse_tla_spec(bad_tla, 10).is_err(),
                "expected err for {bad_tla}"
            );
        }
        let dir = temp_dir("cache-corrupt");
        let _ = fs::create_dir_all(dir.join(".ratchet"));
        let _ = fs::write(dir.join(".ratchet/formal-cache.json"), "{bad");
        let _ = init_formal(&dir, "tla", "ok", false)?;
        let exec = StubExec {
            code: 0,
            stdout: String::new(),
        };
        let checked = run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(checked.passed);
        let _ = fs::write(dir.join(".ratchet/formal-cache.json"), "{}");
        let checked_empty_cache =
            run_formal_check(&dir, &opts(&dir, None, None, false, false), &exec)?;
        assert!(checked_empty_cache.passed);
        let blocker = dir.join("blocker");
        let _ = fs::write(&blocker, "x");
        assert!(write_first_trace(&checked, &blocker.join("x.json")).is_ok());

        let tla_spec = "Init == x = 0\nA == x' = 0\nNext == A\nInv == x = 0\n";
        let _ = fs::write(dir.join("formal/ok.tla"), tla_spec);
        let m_ok =
            "version = 1\n[[model]]\nname = \"ok\"\nbackend = \"tla\"\nspec = \"formal/ok.tla\"\n";
        let _ = fs::write(dir.join(MANIFEST_PATH), m_ok);
        let tla_bite = run_formal_check(&dir, &opts(&dir, None, None, true, true), &exec)?;
        assert!(tla_bite.passed);

        let _ = fs::write(
            dir.join("formal/fail.tla"),
            "Init == x = 0\nA == x' = 1\nNext == A\nInv == x = 0\n",
        );
        let m_fail = "version = 1\n[[model]]\nname = \"fail\"\nbackend = \"tla\"\nspec = \"formal/fail.tla\"\n";
        let _ = fs::write(dir.join(MANIFEST_PATH), m_fail);
        let tla_fail = run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec)?;
        assert!(write_first_trace(&tla_fail, &blocker.join("t.json")).is_err());
        assert!(write_first_trace(&tla_fail, &dir).is_err());
        assert!(write_first_trace(&tla_fail, Path::new("")).is_err());
        assert!(tla_fail.to_json().contains("\"passed\":false"));

        assert!(parse_trace_input("{bad json").is_err());
        assert!(parse_toml_spec("[init]\nx = 0\n[[action]]\nname = \"a\"\nupdates = [1]\n[[invariant]]\nname = \"i\"\nexpr = \"true\"\n", 10).is_err());

        let plain_fail = StubExec {
            code: 1,
            stdout: String::from("prover crashed"),
        };
        let o_plain = opts(&dir, None, Some("crash-prover --flag"), true, false);
        let plain_res = run_formal_check(&dir, &o_plain, &plain_fail)?;
        assert!(!plain_res.passed);
        assert!(plain_res.to_json().contains("external_prover_failure"));

        let _ = fs::write(dir.join("formal/bad_dst.toml"), "not = [");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "version = 1\n[[model]]\nname = \"d\"\nbackend = \"dst\"\nspec = \"formal/bad_dst.toml\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());

        let _ = fs::write(dir.join("formal/bad_dst.toml"), "scenario = \"bogus\"\n");
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());
        let _ = fs::write(
            dir.join("formal/bad_dst.toml"),
            "command = \"sim\"\nreach_sites = [1]\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());
        let _ = fs::write(
            dir.join("formal/bad_dst.toml"),
            "command = \"sim\"\nreach_sites = [\"bad\"]\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());
        let _ = fs::write(
            dir.join("formal/bad_dst.toml"),
            "command = \"sim\"\nseeds = \"bad\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "version = 1\n[[model]]\nname = \"m\"\nbackend = \"tla\"\nspec = \"formal/no_such.toml\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &exec).is_err());

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "version = 1\n[[model]]\nname = \"ok\"\nbackend = \"tla\"\nspec = \"formal/ok.tla\"\nplanted_fault_spec = \"formal/no_fault.tla\"\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, true), &exec).is_err());

        let io_dir = temp_dir("formal-io-err");
        assert_eq!(
            resolve_formal_cache_path(&io_dir),
            io_dir.join(".ratchet/formal-cache.json")
        );
        let _ = fs::write(io_dir.join("formal"), "file-blocker");
        assert!(init_formal(&io_dir, "tla", "x", true).is_err());
        let _ = fs::remove_file(io_dir.join("formal"));
        let _ = fs::create_dir_all(io_dir.join("formal/manifest.toml"));
        assert!(init_formal(&io_dir, "tla", "x", true).is_err());
        let _ = fs::remove_dir_all(io_dir.join("formal/manifest.toml"));
        let _ = fs::create_dir_all(io_dir.join("formal/x.toml"));
        assert!(init_formal(&io_dir, "tla", "x", true).is_err());
        let _ = fs::remove_dir_all(io_dir.join("formal/x.toml"));
        let _ = init_formal(&io_dir, "tla", "x", true)?;
        let _ = fs::write(io_dir.join(".ratchet"), "file-blocker");
        assert!(run_formal_check(&io_dir, &opts(&io_dir, None, None, true, false), &exec).is_err());
        let _ = fs::remove_file(io_dir.join(".ratchet"));
        let _ = fs::create_dir_all(io_dir.join(".ratchet/formal-cache.json"));
        assert!(run_formal_check(&io_dir, &opts(&io_dir, None, None, true, false), &exec).is_err());
        let _ = fs::remove_dir_all(&io_dir);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn formal_audit_enforces_all_seven_tier0_anti_tautology_checks() {
        let dir = temp_dir("audit-all");
        let _ = fs::create_dir_all(dir.join("formal/lean"));
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("quality/bites.d"));
        let _ = fs::create_dir_all(dir.join("crates/kernel/src"));
        let _ = fs::create_dir_all(dir.join("crates/app/src"));
        let _ = fs::create_dir_all(dir.join("crates/test-support/src"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));

        let _ = fs::write(
            dir.join("crates/kernel/src/verified.rs"),
            "pub fn checked_add(a: i64, b: i64) -> Option<i64> { a.checked_add(b) }\n\
             pub const fn helper_id(x: i64) -> i64 { x }\n\
             #[cfg(test)]\nmod tests {\n    use super::*;\n    fn t() { let _ = checked_add(1, 2); }\n}\n",
        );
        let _ = fs::write(
            dir.join("crates/app/src/lib.rs"),
            "// checked_add(1, 2) in comment\n\
             const S: &str = \"helper_id(0)\";\n\
             const R: &str = r#\"helper_id(1)\"#;\n\
             const C: char = 'x';\n\
             const E: char = '\\n';\n\
             pub fn run<'a>(s: &'a str) -> Option<i64> { let _ = s; crate::checked_add(helper_id(1), 2) }\n",
        );
        let _ = fs::write(
            dir.join("crates/test-support/src/lib.rs"),
            "pub fn ignore() { let _ = helper_id(1); }\n",
        );
        let _ = fs::write(
            dir.join("symbolic/src/lib.rs"),
            "#[kani::ensures(|res: &u8| *res >= x)]\nfn inc_sat(x: u8) -> u8 { x.saturating_add(1) }\n\
             #[kani::proof_for_contract(inc_sat)]\nfn proof_contract() { let x: u8 = 1; let _ = inc_sat(x); kani::cover!(true, \"ok\"); }\n\
             #[kani::proof]\nfn proof_plain() { let x: u8 = 1; assert_eq!(x, 1); kani::cover!(x == 1, \"hit\"); }\n",
        );
        let _ = fs::write(
            dir.join("formal/Mutex.tla"),
            "---- MODULE Mutex ----\nInit == x = 0\nAcquire == x = 0 /\\ x' = 1\nReject == x = 1 /\\ x' = 1\nNext ==\n  \\/ Acquire\n  \\/ Reject\nInvBound == x <= 1\nHazardRejectReached == x = 1\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/Mutex.cfg"),
            "SPECIFICATION Spec\nINVARIANTS\n  InvBound\n",
        );
        let _ = fs::write(
            dir.join("formal/lean/Verified.lean"),
            "/- nested /- sorry -/ block -/\nnamespace Demo\ntheorem add_ok (n : Nat) : n + 0 = n := by induction n with | zero => simp | succ k ih => simp [ih]\ntheorem add_ok_non_vacuous_witness (n : Nat) : n + 0 = n := by induction n with | zero => simp | succ k ih => simp [ih]\nend Demo\n",
        );
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"mutex\"\nname = \"drop guard\"\nexpect_violation = \"InvBound\"\nreplace = { old = \"x = 0 /\\\\ x' = 1\", new = \"x' = 2\" }\n\n\
             [[model_bite]]\nmodel = \"kernels\"\nname = \"drop induction\"\nexpect_violation = \"add_ok\"\nreplace = { old = \"n + 0 = n\", new = \"n + 1 = n\" }\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            "[[bite]]\ngate = \"formal\"\nname = \"mutex code departs\"\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.d/lean.toml"),
            "[[bite]]\ngate = \"formal\"\nname = \"lean kernel departs\"\n",
        );
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Model: `formal/**`\n- Mirrors: `crates/app/src/lib.rs`, `crates/kernel/src/verified.rs`\n- Synced: `abcdef1234567`\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_rs_version = \"v0.24.11\"\n\n\
             [[tla_model]]\nname = \"mutex\"\nspec = \"formal/Mutex.tla\"\nconfig = \"formal/Mutex.cfg\"\n\
             mode = \"seeded\"\nmin_states = 2\nmin_depth = 1\n\
             required_actions = [\"Acquire\"]\nnegative_actions = [\"Reject\"]\n\
             hazard_reachability = [\"HazardRejectReached\"]\n\
             driver_cmd = \"emit\"\n\
             negative_mutation = { find = \"x' = 1\", replace = \"x' = 9\" }\n\
             mirrors = [\"crates/app/src/lib.rs\"]\n\
             code_bites = [\"mutex code departs\"]\n\n\
             [[lean_proof]]\nname = \"kernels\"\nroot = \"formal/lean/Verified.lean\"\n\
             aeneas_source = \"crates/kernel/src/verified.rs\"\n\
             aeneas_output = \"formal/lean/Verified.lean\"\n\
             sources = [\"formal/lean/Verified.lean\"]\n\
             theorems = [\"Demo.add_ok\", \"Demo.add_ok_non_vacuous_witness\"]\n\
             witness_theorems = [\"Demo.add_ok_non_vacuous_witness\"]\n\
             allowed_axioms = [\"propext\"]\n\
             mirrors = [\"crates/kernel/src/verified.rs\"]\n\
             code_bites = [\"lean kernel departs\"]\n",
        );

        let clean_git = DynamicExec::new(|_prog, _args| (0, String::new(), String::new()));
        let green = run_formal_audit(&dir, &AuditOptions::default(), &clean_git);
        assert!(green.passed, "findings: {:?}", green.findings);
        assert!(green.format_text().contains("audit: pass"));
        assert!(green.to_json().contains("\"passed\":true"));

        let drifted_git = DynamicExec::new(|_prog, args| {
            if args.first() == Some(&"log") {
                (0, String::from("1111111\n2222222\n"), String::new())
            } else {
                (0, String::new(), String::new())
            }
        });
        let drifted = run_formal_audit(&dir, &AuditOptions::default(), &drifted_git);
        assert!(!drifted.passed);
        assert_eq!(
            drifted.verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::DriftedMirrors,
                detail: drifted.findings[0].message.clone(),
            }
        );
        assert!(drifted.format_text().contains("drifted_mirrors"));
        assert!(drifted.to_json().contains("drifted_mirrors"));

        let branch_with_formal_edit = DynamicExec::new(|_prog, args| {
            if args.first() == Some(&"log") {
                (0, String::from("1111111\n"), String::new())
            } else {
                (0, String::new(), String::new())
            }
        });
        assert!(!run_formal_audit(&dir, &AuditOptions::default(), &branch_with_formal_edit).passed);

        let _ = fs::write(
            dir.join("formal/Orphan.tla"),
            "---- MODULE Orphan ----\n====\n",
        );
        let _ = fs::write(
            dir.join("crates/kernel/src/verified.rs"),
            "pub fn checked_add(a: i64, b: i64) -> Option<i64> { a.checked_add(b) }\n\
             pub fn helper_id(x: i64) -> i64 { x }\n\
             pub fn dead_kernel(x: i64) -> i64 { x }\n",
        );
        let _ = fs::write(
            dir.join("symbolic/src/bad.rs"),
            "#[kani::proof]\nfn vacuous() { let _x = 1; }\n",
        );
        let multi_fail = run_formal_audit(&dir, &AuditOptions::default(), &clean_git);
        assert!(!multi_fail.passed);
        let has_missing_caller = multi_fail
            .findings
            .iter()
            .any(|f| f.reason == UnknownReason::MissingCaller);
        assert!(has_missing_caller);
        let has_orphan = multi_fail
            .findings
            .iter()
            .any(|f| f.check == "orphan-formal-file");
        assert!(has_orphan);
        let has_post = multi_fail
            .findings
            .iter()
            .any(|f| f.check == "kani-postcondition");
        assert!(has_post);
        assert!(multi_fail.findings.iter().any(|f| f.check == "kani-cover"));

        let sym_only = run_formal_audit(
            &dir,
            &AuditOptions {
                manifest: None,
                paths: vec![PathBuf::from("symbolic/src/bad.rs")],
            },
            &clean_git,
        );
        assert!(!sym_only.passed);

        let bounded = ProofVerdict::Bounded {
            states: 10,
            depth: 3,
            reason: String::from("depth limit"),
        };
        let sampled = ProofVerdict::Sampled {
            accepted: 5,
            rejected: 0,
            masked_bits: 2,
        };
        assert_ne!(bounded.status_str(), "proved");
        assert_ne!(sampled.status_str(), "proved");
        assert!(!bounded.is_admissible(false));
        assert!(!sampled.is_admissible(false));

        let app_v1 = fs::read_to_string(dir.join("crates/app/src/lib.rs")).unwrap_or_default();
        let kern_v1 =
            fs::read_to_string(dir.join("crates/kernel/src/verified.rs")).unwrap_or_default();
        let h_app = compute_mirror_ast_hash(&app_v1, None);
        let h_kern = compute_mirror_ast_hash(&kern_v1, None);
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            format!(
                "## Formal verification\n- Model: `formal/**`\n- Mirrors: `crates/app/src/lib.rs`, `crates/kernel/src/verified.rs`\n- Mirror-Hashes: `crates/app/src/lib.rs={h_app}`, `crates/kernel/src/verified.rs={h_kern}`\n"
            ),
        );
        let _ = fs::remove_file(dir.join("formal/Orphan.tla"));
        let _ = fs::remove_file(dir.join("symbolic/src/bad.rs"));
        let _ = fs::write(
            dir.join("crates/kernel/src/verified.rs"),
            "pub fn checked_add(a: i64, b: i64) -> Option<i64> { a.checked_add(b) }\n",
        );
        let _ = fs::write(
            dir.join("crates/app/src/lib.rs"),
            format!("// harmless comment\n{app_v1}\n"),
        );
        let _ = fs::write(
            dir.join("crates/kernel/src/verified.rs"),
            format!("{kern_v1}\n/* whitespace */\n"),
        );
        let ast_ok = run_formal_audit(&dir, &AuditOptions::default(), &drifted_git);
        assert!(
            ast_ok
                .findings
                .iter()
                .all(|f| f.check != "mirror-ast-hash" && f.check != "synced-drift"),
            "findings: {:?}",
            ast_ok.findings
        );
        let _ = fs::write(
            dir.join("crates/app/src/lib.rs"),
            format!("{app_v1}\npub fn drifted_change() -> i32 {{ 42 }}\n"),
        );
        let ast_bad = run_formal_audit(&dir, &AuditOptions::default(), &clean_git);
        assert!(ast_bad.findings.iter().any(|f| {
            f.check == "mirror-ast-hash" && f.reason == UnknownReason::DriftedMirrors
        }));

        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            format!(
                "## Formal verification\n- Model: `formal/**`\n- Mirrors: <placeholder>\n- Mirror-Hashes: `crates/app/src/lib.rs={h_app}`, `crates/kernel/src/verified.rs={h_kern}`\n"
            ),
        );
        let placeholder_rep = run_formal_audit(&dir, &AuditOptions::default(), &clean_git);
        assert!(
            placeholder_rep
                .findings
                .iter()
                .any(|f| f.check == "binding-mirrors")
        );

        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"mutex\"\nname = \"drop guard\"\nexpect_violation = \"InvBound\"\nreplace = { old = \"x = 0 /\\\\ x' = 1\", new = \"x' = 2\" }\n",
        );
        let lean_with_code_bite = run_formal_audit(&dir, &AuditOptions::default(), &clean_git);
        assert!(
            !lean_with_code_bite
                .findings
                .iter()
                .any(|f| f.check == "model-bites" && f.message.contains("kernels"))
        );

        let manifest_without_code_bites = fs::read_to_string(dir.join(MANIFEST_PATH))
            .unwrap_or_default()
            .replace("code_bites = [\"lean kernel departs\"]", "code_bites = []");
        let _ = fs::write(dir.join(MANIFEST_PATH), manifest_without_code_bites);
        let lean_no_bite = run_formal_audit(&dir, &AuditOptions::default(), &clean_git);
        assert!(
            lean_no_bite
                .findings
                .iter()
                .any(|f| f.check == "model-bites" && f.message.contains("kernels"))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn four_wall_formal_check_drives_tla_lean_aeneas_and_kani()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("four-wall");
        let _ = fs::create_dir_all(dir.join("formal/lean"));
        let _ = fs::create_dir_all(dir.join("crates/kernel/src"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));

        let _ = fs::write(
            dir.join("formal/Lock.tla"),
            "---- MODULE Lock ----\nEXTENDS Extra\nInit == x = 0\nTake == x = 0 /\\ x' = 1\nDeny == x = 1 /\\ x' = 1\nNext == Take \\/ Deny\nInvSafe == x <= 1\nHazardDeny == x = 1\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/Extra.tla"),
            "---- MODULE Extra ----\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/Lock.cfg"),
            "SPECIFICATION Spec\nINVARIANTS\n  InvSafe\n",
        );
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"lock\"\nname = \"break safety\"\nexpect_violation = \"InvSafe\"\nreplace = { old = \"x <= 1\", new = \"x < 0\" }\n",
        );
        let _ = fs::write(
            dir.join("crates/kernel/src/k.rs"),
            "pub fn id(x: i64) -> i64 { x }\n",
        );
        let _ = fs::write(
            dir.join("formal/lean/Base.lean"),
            "def baseVal : Nat := 1\n",
        );
        let _ = fs::write(
            dir.join("formal/lean/Extracted.lean"),
            "import Base\ntheorem id_ok : baseVal = 1 := rfl\n",
        );
        let _ = fs::write(
            dir.join("symbolic/src/lib.rs"),
            "#[kani::proof]\nfn verify_id() { let x: u8 = 1; assert!(x == 1); kani::cover!(x == 1, \"one\"); }\n",
        );

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"fake-tla\"\nlean_bin = \"fake-lean\"\nkani_cmd = \"fake-kani\"\n\n\
             [[tla_model]]\nname = \"lock\"\nspec = \"formal/Lock.tla\"\nconfig = \"formal/Lock.cfg\"\n\
             mode = \"seeded\"\nmin_states = 10\nmin_depth = 3\n\
             required_actions = [\"Take\"]\nnegative_actions = [\"Deny\"]\n\
             hazard_reachability = [\"HazardDeny\"]\n\
             driver_cmd = \"emit-traces\"\n\
             negative_mutation = { find = \"action: Deny\", replace = \"action: Bogus\" }\n\n\
             [[lean_proof]]\nname = \"lean_id\"\nroot = \"formal/lean/Extracted.lean\"\n\
             sources = [\"formal/lean/Base.lean\", \"formal/lean/Extracted.lean\"]\n\
             theorems = [\"id_ok\"]\n\
             allowed_axioms = [\"propext\"]\n\
             differential_cmd = \"run-diff\"\n\n\
             [[aeneas_model]]\nname = \"aeneas_only\"\n\
             aeneas_source = \"crates/kernel/src/k.rs\"\n\
             aeneas_output = \"formal/lean/Base.lean\"\n\
             prover_cmd = \"fake-aeneas\"\n\n\
             [[kani_model]]\nname = \"kani_id\"\nspec = \"symbolic/src/lib.rs\"\n",
        );

        let exec = DynamicExec::new(|cmd, _args| {
            if cmd.contains("emit-traces") {
                for tok in cmd.split_whitespace() {
                    if let Some(val) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT=") {
                        let p = val.trim_matches('\'');
                        let _ = fs::write(p, "action: Take\naction: Deny\nseed: primary\n");
                    } else if let Some(val) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT_ALT=") {
                        let p = val.trim_matches('\'');
                        let _ = fs::write(p, "action: Deny\naction: Take\nseed: alt\n");
                    }
                }
                return (0, String::new(), String::new());
            }
            if cmd.contains("fake-tla") {
                if cmd.contains("--scenario") {
                    let is_bad = cmd.contains("corrupted.scenario");
                    return if is_bad {
                        (1, String::new(), String::from("corrupted trace rejected"))
                    } else {
                        (0, String::from("scenario ok"), String::new())
                    };
                }
                for part in cmd.split('\'') {
                    if part.ends_with("Lock.tla")
                        && let Ok(spec_body) = fs::read_to_string(part)
                    {
                        if spec_body.contains("NotHazardDeny") {
                            return (
                                1,
                                String::from("Invariant NotHazardDeny is violated."),
                                String::new(),
                            );
                        }
                        if spec_body.contains("x < 0") {
                            return (
                                1,
                                String::from("Invariant InvSafe is violated."),
                                String::new(),
                            );
                        }
                    }
                }
                return (
                    0,
                    String::from("Reachable states: 25\nMax depth: 4\n"),
                    String::new(),
                );
            }
            if cmd.contains("fake-aeneas") {
                for tok in cmd.split([';', ' ']) {
                    if let Some(val) = tok.strip_prefix("RATCHET_AENEAS_OUT_FILE=") {
                        let p = val.trim_matches('\'');
                        let _ = fs::write(p, "def baseVal : Nat := 1\n");
                    }
                }
                return (0, String::new(), String::new());
            }
            if cmd.contains("fake-lean") {
                if cmd.contains("_AxiomCheck.lean") {
                    return (
                        0,
                        String::from("'id_ok' depends on axioms: [propext]\n"),
                        String::new(),
                    );
                }
                return (0, String::new(), String::new());
            }
            (
                0,
                String::from("Status: SATISFIED (kani::cover one)\nVERIFICATION:- SUCCESSFUL\n"),
                String::new(),
            )
        });

        let check_opts = CheckOptions::new(dir.join(MANIFEST_PATH));
        let report = run_formal_check(&dir, &check_opts, &exec)?;
        assert!(report.passed, "results: {:?}", report.results);
        assert_eq!(report.results.len(), 4);
        assert_eq!(report.verdict.status_str(), "proved");

        let bad_kani_exec = DynamicExec::new(|_cmd, _args| {
            (
                0,
                String::from("Property cover 1: Status: UNSATISFIED\n"),
                String::new(),
            )
        });
        let mut kani_only = CheckOptions::new(dir.join(MANIFEST_PATH));
        kani_only.model_filter = Some(String::from("kani_id"));
        kani_only.no_cache = true;
        let kani_fail = run_formal_check(&dir, &kani_only, &bad_kani_exec)?;
        assert!(!kani_fail.passed);
        let is_kani_inc = matches!(
            kani_fail.results[0].verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::IncompleteSpace,
                ..
            }
        );
        assert!(is_kani_inc);

        let bad_axiom_exec = DynamicExec::new(|cmd, _args| {
            if cmd.contains("_AxiomCheck.lean") {
                (
                    0,
                    String::from("'id_ok' depends on axioms: [ custom_bad_axiom ]\n"),
                    String::new(),
                )
            } else {
                (0, String::new(), String::new())
            }
        });
        let mut lean_only = CheckOptions::new(dir.join(MANIFEST_PATH));
        lean_only.model_filter = Some(String::from("lean_id"));
        lean_only.no_cache = true;
        let lean_fail = run_formal_check(&dir, &lean_only, &bad_axiom_exec)?;
        assert!(!lean_fail.passed);
        let is_forbidden_ax = matches!(
            lean_fail.results[0].verdict,
            ProofVerdict::Unknown {
                reason: UnknownReason::ForbiddenAxiom,
                ..
            }
        );
        assert!(is_forbidden_ax);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn prover_resolvers_metrics_and_worktree_cache_cover_all_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::json::JsonValue;

        assert_eq!(ProofVerdict::from_json_value(&JsonValue::Null), None);
        let bogus_v = JsonValue::Object(vec![(
            String::from("status"),
            JsonValue::Str(String::from("other")),
        )]);
        assert_eq!(ProofVerdict::from_json_value(&bogus_v), None);

        let mf_res = parse_manifest(
            "[[lean_proof]]\nname = \"ov\"\nbackend = \"aeneas\"\nsources = [\"formal/lean/S.lean\"]\n\
             [[kani_model]]\nname = \"kh\"\nharness = \"symbolic/src/h.rs\"\n\
             [[kani_model]]\nname = \"kd\"\n",
        );
        let mf = mf_res?;
        assert_eq!(mf.models[0].backend, FormalBackend::Aeneas);
        assert_eq!(mf.models[1].spec, "symbolic/src/h.rs");
        assert_eq!(mf.models[2].spec, "symbolic/src/lib.rs");

        assert_ne!(super::first_env_var(&["__RATCHET_NO_VAR__", "PATH"]), "");
        assert_eq!(super::first_env_var(&["__RATCHET_NO_VAR__"]), "");
        assert_eq!(
            super::cache_roots_from("/custom")[0],
            PathBuf::from("/custom")
        );
        assert!(super::cache_roots_from("").len() >= 2);
        assert!(super::cache_roots().len() >= 2);

        let dir = temp_dir("resolvers");
        let mut meta = super::FormalMeta::default();
        assert_eq!(
            super::resolve_tla_binary_in(&meta, "env-tla", &[])?,
            "env-tla"
        );
        meta.tla_bin = String::from("meta-tla");
        assert_eq!(
            super::resolve_tla_binary_in(&meta, "env-tla", &[])?,
            "meta-tla"
        );
        meta.tla_bin.clear();
        assert_eq!(super::resolve_tla_binary_in(&meta, "", &[])?, "tla-rs");
        meta.tla_rs_version = String::from("v0.99.0");
        let mac_dir = dir.join("morpheus-tla-rs-v0.99.0");
        let _ = fs::create_dir_all(&mac_dir);
        let _ = fs::write(mac_dir.join("tla-macos-arm64"), "bin");
        assert!(
            super::resolve_tla_binary_in(&meta, "", std::slice::from_ref(&dir))?
                .contains("tla-macos-arm64")
        );
        meta.tla_rs_version.clear();
        let lin_dir = dir.join("morpheus-tla-rs-v0.24.11");
        let _ = fs::create_dir_all(&lin_dir);
        let _ = fs::write(lin_dir.join("tla-linux-amd64"), "corrupt");
        assert!(super::resolve_tla_binary_in(&meta, "", std::slice::from_ref(&dir)).is_err());
        let _ = super::resolve_tla_binary(&super::FormalMeta::default());

        assert_eq!(
            super::resolve_lean_binary_in(&meta, "env-lean", &[]),
            "env-lean"
        );
        meta.lean_bin = String::from("meta-lean");
        assert_eq!(super::resolve_lean_binary_in(&meta, "", &[]), "meta-lean");
        meta.lean_bin.clear();
        assert_eq!(super::resolve_lean_binary_in(&meta, "", &[]), "lean");
        meta.lean_version = String::from("v4.99.0");
        let ldir = dir.join("morpheus-lean-v4.99.0/lean-4.99.0-darwin/bin");
        let _ = fs::create_dir_all(&ldir);
        let _ = fs::write(ldir.join("lean"), "bin");
        assert!(
            super::resolve_lean_binary_in(&meta, "", std::slice::from_ref(&dir)).contains("4.99.0")
        );
        let _ = super::resolve_lean_binary(&super::FormalMeta::default());

        let both_set = |k: &str| {
            if k == "RATCHET_TLA_BIN" {
                String::from("/opt/tla")
            } else if k == "MORPHEUS_TLA_BIN" {
                String::from("/old/tla")
            } else {
                String::new()
            }
        };
        assert_eq!(
            super::resolve_formal_env_with(&["RATCHET_TLA_BIN"], "MORPHEUS_TLA_BIN", &both_set),
            (String::from("/opt/tla"), None)
        );
        assert_eq!(
            super::resolve_formal_env_with(&["MISSING_PRIMARY"], "MORPHEUS_TLA_BIN", &both_set),
            (
                String::from("/old/tla"),
                Some(String::from(
                    "warning: MORPHEUS_TLA_BIN is deprecated; use MISSING_PRIMARY instead"
                ))
            )
        );
        assert_eq!(
            super::resolve_formal_env_with(&["RATCHET_TLA_BIN"], "MORPHEUS_TLA_BIN", &|k| {
                if k == "MORPHEUS_TLA_BIN" {
                    String::from("/old/tla")
                } else {
                    String::new()
                }
            }),
            (
                String::from("/old/tla"),
                Some(String::from(
                    "warning: MORPHEUS_TLA_BIN is deprecated; use RATCHET_TLA_BIN instead"
                ))
            )
        );
        assert_eq!(
            super::resolve_formal_env_with(&["RATCHET_TLA_BIN"], "MORPHEUS_TLA_BIN", &|_| {
                String::new()
            }),
            (String::new(), None)
        );
        let mut warn_buf = Vec::new();
        assert_eq!(
            super::resolve_formal_env_into(
                &["RATCHET_TLA_BIN"],
                "MORPHEUS_TLA_BIN",
                &|k| if k == "MORPHEUS_TLA_BIN" {
                    String::from("/old/tla")
                } else {
                    String::new()
                },
                &mut warn_buf,
            ),
            "/old/tla"
        );
        assert!(String::from_utf8_lossy(&warn_buf).contains("MORPHEUS_TLA_BIN is deprecated"));

        let pg_model = super::ModelEntry {
            name: String::from("pg_test"),
            backend: super::FormalBackend::Tla,
            spec: String::new(),
            config: String::new(),
            sources: Vec::new(),
            mirrors: Vec::new(),
            prover_cmd: String::new(),
            prover_version: String::new(),
            allowed_axioms: Vec::new(),
            differential_cmd: String::new(),
            differential_pkg: String::new(),
            differential_test: String::new(),
            driver_cmd: String::new(),
            driver_pkg: String::from("pkg"),
            driver_test: String::from("tst"),
            needs_pg: true,
            mode: String::new(),
            max_states: 0,
            min_states: 0,
            min_states_explicit: None,
            min_depth: 0,
            min_depth_explicit: None,
            max_depth: None,
            allow_bounded: false,
            hazard_reachability: Vec::new(),
            required_actions: Vec::new(),
            negative_actions: Vec::new(),
            negative_mutation: None,
            theorems: Vec::new(),
            witness_theorems: Vec::new(),
            aeneas_source: None,
            aeneas_crate_name: String::new(),
            aeneas_output: None,
            code_bites: Vec::new(),
            planted_fault_spec: String::new(),
        };
        let trace = dir.join("t.scenario");
        let alt = dir.join("a.scenario");
        let wrapped = super::build_tla_driver_shell_with(
            &dir,
            &pg_model,
            &trace,
            &alt,
            "1",
            "2",
            "",
            "custom-pg --",
        );
        assert!(wrapped.contains("custom-pg -- cargo nextest run"));
        let plain =
            super::build_tla_driver_shell_with(&dir, &pg_model, &trace, &alt, "1", "2", "", "");
        assert!(!plain.contains("with_pg.py"));
        let scripts_dir = dir.join("scripts");
        let _ = fs::create_dir_all(&scripts_dir);
        let _ = fs::write(scripts_dir.join("with_pg.py"), "");
        let legacy_pg =
            super::build_tla_driver_shell_with(&dir, &pg_model, &trace, &alt, "1", "2", "", "");
        assert!(legacy_pg.contains("python3 scripts/with_pg.py -- cargo nextest run"));

        meta.aeneas_version = String::from("vtest");
        let adir = dir.join("morpheus-aeneas-vtest");
        let _ = fs::create_dir_all(&adir);
        let _ = fs::write(adir.join("charon"), "c");
        let _ = fs::write(adir.join("aeneas"), "a");
        let (ch, ae) =
            super::resolve_charon_and_aeneas_in(&meta, "", "", std::slice::from_ref(&dir));
        assert!(ch.contains("charon") && ae.contains("aeneas"));
        assert_eq!(
            super::resolve_charon_and_aeneas_in(&meta, "", "", &[]),
            (String::from("charon"), String::from("aeneas"))
        );
        meta.charon_bin = String::from("mc");
        meta.aeneas_bin = String::from("ma");
        assert_eq!(
            super::resolve_charon_and_aeneas_in(&meta, "", "", &[]),
            (String::from("mc"), String::from("ma"))
        );
        let _ = super::resolve_charon_and_aeneas(&super::FormalMeta::default());

        meta.kani_cmd.clear();
        assert_eq!(
            super::resolve_kani_cmd(&meta, "ov-kani", "env-k"),
            "ov-kani"
        );
        assert_eq!(super::resolve_kani_cmd(&meta, "", "env-k"), "env-k");
        assert_eq!(super::resolve_kani_cmd(&meta, "", ""), "cargo kani");
        meta.kani_cmd = String::from("meta-k");
        assert_eq!(super::resolve_kani_cmd(&meta, "", "env-k"), "meta-k");

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn prover_outcomes_and_shared_worktree_cache_cover_all_branches()
    -> Result<(), Box<dyn std::error::Error>> {
        let tlc =
            "1,234 distinct states found.\nThe depth of the complete state graph search is 9.\n";
        assert_eq!(
            super::parse_prover_states_and_depth(tlc),
            (Some(1234), Some(9))
        );

        let mut model = parse_manifest("[[tla_model]]\nname = \"m\"\nspec = \"formal/M.tla\"\nmin_states = 20\nmin_depth = 5\n")?.models.remove(0);
        let low_states = CommandOutput {
            exit_code: 0,
            stdout: String::from("Reachable states: 5\nMax depth: 6\n"),
            stderr: String::new(),
            duration_ms: 1,
        };
        assert_eq!(
            super::prover_output_to_outcome("m", &model, &low_states, false)
                .violated_invariant
                .as_deref(),
            Some("min_states_floor")
        );
        let low_depth = CommandOutput {
            exit_code: 0,
            stdout: String::from("Reachable states: 25\nMax depth: 2\n"),
            stderr: String::new(),
            duration_ms: 1,
        };
        assert_eq!(
            super::prover_output_to_outcome("m", &model, &low_depth, false)
                .violated_invariant
                .as_deref(),
            Some("min_depth_floor")
        );
        let bounded_out = CommandOutput {
            exit_code: 0,
            stdout: String::from("State limit reached\nReachable states: 25\nMax depth: 6\n"),
            stderr: String::new(),
            duration_ms: 1,
        };
        assert!(!super::prover_output_to_outcome("m", &model, &bounded_out, false).passed);
        assert!(super::prover_output_to_outcome("m", &model, &bounded_out, true).passed);

        let repo = temp_dir("git-common-cache");
        let wt = temp_dir("git-common-wt");
        let _ = fs::remove_dir_all(&wt);
        let _ = fs::create_dir_all(repo.join("formal"));
        let _ = fs::create_dir_all(repo.join("crates/c1/tests"));
        let _ = fs::create_dir_all(repo.join("crates/c2/tests/diff_t"));
        let _ = fs::write(repo.join("formal/M.tla"), "EXTENDS A, , B\n");
        let _ = fs::write(repo.join("formal/A.tla"), "---- MODULE A ----\n====\n");
        let _ = fs::write(repo.join("crates/c1/tests/diff_t.rs"), "fn t() {}\n");
        let _ = fs::write(repo.join("crates/c2/tests/diff_t/main.rs"), "fn m() {}\n");
        let _ = fs::write(repo.join("crates/c1/lib.rs"), "pub fn k() {}\n");
        model.mirrors = vec![String::from("crates/c1/lib.rs")];
        model.differential_test = String::from("diff_t");
        let inputs = super::collect_transitive_formal_inputs(&repo, &model);
        assert!(inputs.iter().any(|p| p == "formal/A.tla"));
        assert!(inputs.iter().any(|p| p == "crates/c1/tests/diff_t.rs"));
        assert!(inputs.iter().any(|p| p == "crates/c2/tests/diff_t/main.rs"));

        for args in [
            &["init"][..],
            &["config", "user.email", "t@example.com"],
            &["config", "user.name", "Tester"],
            &["add", "."],
            &["commit", "-m", "init"],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()?;
            assert!(status.success());
        }
        let wt_str = wt.to_string_lossy().into_owned();
        let wt_ok = std::process::Command::new("git")
            .args(["worktree", "add", &wt_str, "-b", "wt-test"])
            .current_dir(&repo)
            .status()?;
        assert!(wt_ok.success());
        let cache_p = resolve_formal_cache_path(&wt);
        assert_eq!(cache_p, resolve_formal_cache_path(&repo));
        let _ = fs::create_dir_all(cache_p.parent().unwrap_or(&repo));
        let _ = fs::write(
            &cache_p,
            "{\"version\":2,\"entries\":{\"k1\":{\"passed\":true,\"states_explored\":3},\"k2\":{\"passed\":false}}}\n",
        );
        let loaded = super::load_cache(&wt);
        assert_eq!(
            loaded.get("k1").map(|r| r.verdict.status_str()),
            Some("proved")
        );
        assert_eq!(
            loaded.get("k2").map(|r| r.verdict.status_str()),
            Some("unknown")
        );

        let _ = fs::remove_dir_all(&wt);
        let _ = fs::remove_dir_all(&repo);
        Ok(())
    }

    #[test]
    fn rust_and_lean_lexers_and_bfs_edge_cases_cover_all_branches()
    -> Result<(), Box<dyn std::error::Error>> {
        let term_res = parse_toml_spec(
            "[init]\nx = 0\n[[action]]\nname = \"once\"\nguard = \"x == 0\"\nupdates = [\"x = 1\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"x <= 1\"\n",
            10,
        );
        let term = term_res?;
        let done_at_1 = run_bfs_model_check_with_bounds("m", &term, 1, 1, Some(1), false)?;
        assert!(done_at_1.passed);
        let bad_res = parse_toml_spec(
            "[init]\nx = 0\n[[action]]\nname = \"bad\"\nguard = \"1 + true\"\nupdates = [\"x = 1\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"true\"\n",
            10,
        );
        let bad_guard = bad_res?;
        assert!(run_bfs_model_check("m", &bad_guard, 1).is_err());

        let lean_txt = "/- multi\nline -/\nlet s := \"a\\\nb\nc\"\n";
        assert!(strip_lean_comments(lean_txt).contains('\n'));
        let esc = super::scan_lean_audit_escapes(
            "x.lean",
            "axiom a : Prop\nprivate axiom b : Prop\ntheorem t : True := by sorry\n",
        );
        assert_eq!(esc.len(), 3);
        assert_eq!(
            super::parse_backticked_items("`one` `unclosed"),
            vec!["one"]
        );

        let rust_sample = "/* outer /* inner */ \n end */\n\
            let s = \"a\\\"b\nc\";\n\
            let r#type = 1;\n\
            let raw = r#\"line1\nline2\"#;\n\
            let ch = '\\x41';\n\
            let bad_ch = '\\x123456789012;\n\
            let unterm = r\"eof";
        let stripped_rs = super::strip_rust_comments_and_strings(rust_sample);
        assert!(stripped_rs.contains("r#type"));

        let cfg_sample = "# [ cfg(not( [test] )) ]\n#foo\n\
            #[cfg(test)]\n#[allow(\ndead_code)]\nmod tests;\n\
            #[cfg(test)]\nmod inline\n{\n    fn inner() { if true { } }\n}\n\
            pub struct S;\npub fn real_fn() {}\n\
            #[cfg(test)]\nmod eof_unterminated";
        let prod = super::strip_rust_cfg_test_blocks(cfg_sample);
        assert!(!prod.contains("inner"));
        assert_eq!(super::extract_rust_pub_fns(&prod), vec!["real_fn"]);
        assert!(super::contains_rust_fn_call(
            "foo_bar(1); fn foo() {} foo  (2);",
            "foo"
        ));
        assert!(!super::contains_rust_fn_call(
            "foo_bar(1); fn foo() {}",
            "foo"
        ));
        assert!(super::is_rust_test_source_path("crates/a/src/foo_tests.rs"));

        let mut kfindings = Vec::new();
        super::audit_kani_file("s.rs", "#[kani::proof]\nstruct NoFn;", &mut kfindings);
        super::audit_kani_file("s.rs", "#[kani::proof]\nfn decl();", &mut kfindings);
        super::audit_kani_file(
            "s.rs",
            "#[kani::proof]\nfn ok() { if true { assert!(true); } kani::cover!(true, \"c\"); }\n\
             #[kani::proof_for_contract(target)]\nfn bad_c() { kani::cover!(true, \"c\"); }\n",
            &mut kfindings,
        );
        assert_eq!(kfindings.len(), 1);
        Ok(())
    }

    #[test]
    fn formal_audit_binding_synced_and_quality_bite_edges() {
        let dir = temp_dir("audit-edges-1");
        let noop = DynamicExec::new(|_, _| (0, String::new(), String::new()));

        let missing_mf = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(!missing_mf.passed);

        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[model]]\nname = \"d\"\nbackend = \"dst\"\nspec = \"formal/d.toml\"\n",
        );
        let no_binding = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(no_binding.findings.iter().any(|f| f.check == "binding"));

        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(dir.join("docs/process/binding.md"), "# Empty\n");
        let r1 = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(r1.findings.iter().any(|f| f.check == "binding-mirrors"));
        assert!(r1.findings.iter().any(|f| f.check == "binding-synced"));

        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Mirrors: <paths>\n- Synced: bad-sha\n",
        );
        let r2 = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(
            r2.findings
                .iter()
                .any(|f| f.message.contains("placeholder"))
        );
        assert!(
            r2.findings
                .iter()
                .any(|f| f.message.contains("invalid commit SHA"))
        );

        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Mirrors: none\n- Synced: `1234567`\n",
        );
        let non_anc = DynamicExec::new(|_, _| (1, String::new(), String::new()));
        let r3 = run_formal_audit(&dir, &AuditOptions::default(), &non_anc);
        assert!(r3.findings.iter().any(|f| f.check == "synced-ancestry"));
        let r_empty_mir = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(r_empty_mir.passed);

        let _ = fs::write(dir.join("src_mir.rs"), "pub fn m() {}\n");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[model]]\nname = \"d\"\nbackend = \"dst\"\nspec = \"formal/d.toml\"\nmirrors = [\"src_mir.rs\"]\n",
        );
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Mirrors: `src_mir.rs`\n- Synced: `1234567`\n",
        );
        let log_err = DynamicExec::new(|_, args| {
            if args.first() == Some(&"log") {
                (1, String::new(), String::from("bad range"))
            } else {
                (0, String::new(), String::new())
            }
        });
        assert!(!run_formal_audit(&dir, &AuditOptions::default(), &log_err).passed);

        let drifted_log = DynamicExec::new(|_, args| match args.first().copied() {
            Some("log") => (0, String::from("aaaa111\n"), String::new()),
            _ => (0, String::new(), String::new()),
        });
        let r_drift = run_formal_audit(&dir, &AuditOptions::default(), &drifted_log);
        assert!(!r_drift.passed);
        assert!(r_drift.findings.iter().any(|f| f.check == "synced-drift"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_audit_aeneas_kani_and_missing_bites_edges() {
        let dir = temp_dir("audit-edges-2a");
        let noop = StubExec {
            code: 0,
            stdout: String::new(),
        };
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/k0.rs"), "pub fn k0() {}\n");
        let mf_nocrate = dir.join("nocrate.toml");
        let _ = fs::write(
            &mf_nocrate,
            "[[aeneas_model]]\nname = \"a0\"\naeneas_source = \"src/k0.rs\"\n",
        );
        let r_nocrate = run_formal_audit(
            &dir,
            &AuditOptions {
                manifest: Some(mf_nocrate),
                paths: Vec::new(),
            },
            &noop,
        );
        assert!(!r_nocrate.passed);

        let ext_kani = temp_dir("audit-ext-kani");
        let ext_rs = ext_kani.join("ext.rs");
        let _ = fs::write(&ext_rs, "#[kani::proof]\nfn ext_bad() {}\n");
        let ext_rep = run_formal_audit(
            &dir,
            &AuditOptions {
                manifest: None,
                paths: vec![ext_rs, PathBuf::from("symbolic/README.md")],
            },
            &noop,
        );
        assert!(!ext_rep.passed);
        let _ = fs::remove_dir_all(&ext_kani);

        let mf_path = dir.join("custom-manifest.toml");
        let _ = fs::write(
            &mf_path,
            "[[tla_model]]\nname = \"m_missing\"\nspec = \"formal/No.tla\"\nmirrors = [\"missing_mir.rs\"]\n\
             [[aeneas_model]]\nname = \"a_miss\"\naeneas_source = \"src/no_such.rs\"\n",
        );
        let r_no_formal_dir = run_formal_audit(
            &dir,
            &AuditOptions {
                manifest: Some(mf_path),
                paths: Vec::new(),
            },
            &noop,
        );
        let has_req = r_no_formal_dir
            .findings
            .iter()
            .any(|f| f.message.contains("missing required"));
        assert!(has_req);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_audit_tla_lean_and_model_bite_negative_edges() {
        let dir = temp_dir("audit-edges-2b");
        let noop = DynamicExec::new(|_, _| (0, String::new(), String::new()));
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::create_dir_all(dir.join("quality/bites.d"));
        let _ = fs::create_dir_all(dir.join("crates/a/src/sub"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(dir.join("quality/bites.toml"), "not = [");
        let _ = fs::write(dir.join("quality/bites.d/non_utf8.toml"), [0xff]);
        let _ = fs::write(dir.join("quality/bites.d/non_tbl.toml"), "bite = [1]\n");
        let _ = fs::write(dir.join("crates/a/src/bad.rs"), [0xff]);
        let _ = fs::write(dir.join("crates/a/src/empty_k.rs"), "const X: i32 = 1;\n");
        let _ = fs::write(
            dir.join("crates/a/src/real_k.rs"),
            "pub fn k1() { let _ = k2(); }\n",
        );
        let _ = fs::write(dir.join("crates/a/src/real_k2.rs"), "pub fn k2() {}\n");
        let _ = fs::write(dir.join("crates/a/src/sub/mod.rs"), "pub fn sub() {}\n");
        let _ = fs::write(
            dir.join("symbolic/src/existing.rs"),
            "#[kani::proof]\nfn ok() { assert!(true); kani::cover!(true, \"c\"); }\n",
        );
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Mirrors: `extra_only_in_binding.rs`\n- Synced: `1234567`\n",
        );
        let _ = fs::write(dir.join(MODEL_BITES_PATH), "not = [");
        let _ = fs::write(
            dir.join("formal/M.tla"),
            "---- MODULE M ----\nInit == x = 0\nAct == x' = 1\nNext ==\n  \\/ Act\n\nInv == x <= 1\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/L.lean"),
            "axiom bad : Prop\ntheorem t : True := by sorry\n",
        );
        let _ = fs::write(dir.join("formal/M2.cfg"), "SPECIFICATION Spec\n");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[tla_model]]\nname = \"m\"\nspec = \"formal/M.tla\"\nconfig = \"formal/Missing.cfg\"\n\
             planted_fault_spec = \"formal/Fault.tla\"\n\
             mode = \"bogus\"\nmin_states = 0\nrequired_actions = [\"MissingAct\"]\n\
             hazard_reachability = [\"MissingHaz\"]\ndriver_cmd = \"drv\"\ncode_bites = [\"unknown_cb\"]\n\
             [[tla_model]]\nname = \"m_nodrv\"\nspec = \"formal/M.tla\"\nconfig = \"formal/M2.cfg\"\n\
             [[lean_proof]]\nname = \"l1\"\nspec = \"formal/Missing.lean\"\n\
             aeneas_source = \"crates/a/src/missing_k.rs\"\naeneas_output = \"formal/Other.lean\"\n\
             [[lean_proof]]\nname = \"l2\"\nspec = \"formal/L.lean\"\n\
             aeneas_source = \"crates/a/src/empty_k.rs\"\n\
             theorems = [\"t\"]\nwitness_theorems = [\"bad_name\", \"not_in_thms_witness\"]\n\
             [[aeneas_model]]\nname = \"a1\"\naeneas_source = \"crates/a/src/real_k.rs\"\n\
             [[aeneas_model]]\nname = \"a2\"\naeneas_source = \"crates/a/src/real_k2.rs\"\n\
             [[kani_model]]\nname = \"k_ok\"\nspec = \"symbolic/src/existing.rs\"\n\
             [[kani_model]]\nname = \"k_miss\"\nspec = \"symbolic/src/no_such.rs\"\n",
        );
        assert!(!run_formal_audit(&dir, &AuditOptions::default(), &noop).passed);

        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[bite]]\nspec = \"formal/M.tla\"\nfind = \"not-there\"\nreplace = \"y\"\nexpect_violation = \"FAIL\"\n",
        );
        let r_bad_bite = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        let has_anc = r_bad_bite
            .findings
            .iter()
            .any(|f| f.message.contains("anchor missing"));
        let has_exp = r_bad_bite
            .findings
            .iter()
            .any(|f| f.message.contains("concrete expect_violation"));
        assert!(has_anc && has_exp);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn four_wall_tla_hazard_and_bite_failures_are_covered() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = temp_dir("tla-neg-1");
        let _ = fs::create_dir_all(dir.join("formal"));
        let base_tla = "---- MODULE T ----\nInit == x = 0\nA == x' = 1\nNext == A\nInv == x <= 1\nHaz == x = 1\n====\n";
        let _ = fs::write(
            dir.join("formal/NoEnd.tla"),
            "Init == x = 0\nNext == x' = 0\n",
        );
        let _ = fs::write(dir.join("formal/T.tla"), base_tla);

        let ok_prover = DynamicExec::new(|_, _| {
            (
                0,
                String::from("Reachable states: 4\nMax depth: 2\n"),
                String::new(),
            )
        });

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/NoEnd.tla\"\nhazard_reachability = [\"Haz\"]\n",
        );
        assert!(run_formal_check(&dir, &opts(&dir, None, None, true, false), &ok_prover).is_err());

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\nhazard_reachability = [\"Haz\"]\n",
        );
        let unreach = run_formal_check(&dir, &opts(&dir, None, None, true, false), &ok_prover)?;
        assert!(!unreach.passed);

        let _ = fs::write(dir.join("formal/T.cfg"), "SPECIFICATION Spec\n");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\nconfig = \"formal/T.cfg\"\n",
        );
        let ok_nodrv = run_formal_check(&dir, &opts(&dir, None, None, true, false), &ok_prover)?;
        assert!(ok_nodrv.passed);
        let fail_base = DynamicExec::new(|_, _| (1, String::from("boom"), String::new()));
        let b0 = run_formal_check(&dir, &opts(&dir, None, None, true, false), &fail_base)?;
        assert!(!b0.passed);

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\n",
        );
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"t\"\nfind = \"missing_anchor\"\nreplace = \"y\"\nexpect_violation = \"Inv\"\n",
        );
        let o_ftla = opts(&dir, None, Some("ftla"), true, false);
        let b1 = run_formal_check(&dir, &o_ftla, &ok_prover)?;
        assert!(!b1.passed);

        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"t\"\nfind = \"x <= 1\"\nreplace = \"x < 0\"\nexpect_violation = \"FAIL\"\n",
        );
        let b2 = run_formal_check(&dir, &o_ftla, &ok_prover)?;
        assert!(!b2.passed);

        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"t\"\nfind = \"x <= 1\"\nreplace = \"x < 0\"\nexpect_violation = \"Inv\"\n",
        );
        let b3 = run_formal_check(&dir, &o_ftla, &ok_prover)?;
        assert!(!b3.passed);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn four_wall_tla_trace_conformance_failures_are_covered()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("tla-neg-2");
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(
            dir.join("formal/T.tla"),
            "---- MODULE T ----\nInit == x = 0\nA == x' = 1\nNext == A\nInv == x <= 1\n====\n",
        );
        let _ = fs::write(dir.join("formal/T.cfg"), "SPECIFICATION Spec\n");
        for case in 0..9 {
            let needs_pg = case < 4;
            let neg_line = if case == 8 {
                ""
            } else {
                "negative_mutation = { find = \"target_tok\", replace = \"bad_tok\" }\n"
            };
            let _ = fs::write(
                dir.join(MANIFEST_PATH),
                format!(
                    "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\nconfig = \"formal/T.cfg\"\n\
                     mode = \"seeded\"\nrequired_actions = [\"A\"]\ndriver_pkg = \"pkg\"\ndriver_test = \"tst\"\nneeds_pg = {needs_pg}\n{neg_line}"
                ),
            );
            let ex = DynamicExec::new(move |cmd, _| {
                if cmd.contains("nextest") {
                    if case == 0 {
                        return (1, String::new(), String::from("drv fail"));
                    }
                    for tok in cmd.split_whitespace() {
                        if let Some(v) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT=")
                            && case >= 2
                        {
                            let body = if case >= 7 {
                                "action: A\ntarget_tok\n"
                            } else if case == 5 {
                                "action: Other\n"
                            } else {
                                "action: A\n1\n"
                            };
                            let _ = fs::write(v.trim_matches('\''), body);
                        }
                        if let Some(v) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT_ALT=")
                            && case >= 4
                        {
                            let body = if case == 4 {
                                "action: A\n1\n"
                            } else {
                                "action: A\n2\n"
                            };
                            let _ = fs::write(v.trim_matches('\''), body);
                        }
                    }
                    return (0, String::new(), String::new());
                }
                if cmd.contains("--scenario") {
                    if case == 2 || (case == 6 && cmd.contains(".alt.scenario")) {
                        return (1, String::new(), String::from("rej"));
                    }
                    return (0, String::new(), String::new());
                }
                (
                    0,
                    String::from("Reachable states: 4\nMax depth: 2\n"),
                    String::new(),
                )
            });
            let mut c_opts = opts(&dir, None, None, true, false);
            if case == 8 {
                c_opts.seed = String::from("alpha");
            }
            let r = run_formal_check(&dir, &c_opts, &ex)?;
            assert_eq!(r.passed, case == 8, "unexpected status on case {case}");
        }
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn four_wall_tla_missing_actions_and_neg_mutation_absent_are_covered()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("tla-neg-3");
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(
            dir.join("formal/T.tla"),
            "---- MODULE T ----\nInit == x = 0\nA == x' = 1\nNext == A\nInv == x <= 1\n====\n",
        );
        let _ = fs::write(dir.join("formal/T.cfg"), "SPECIFICATION Spec\n");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\nconfig = \"formal/T.cfg\"\n\
             required_actions = [\"A\"]\ndriver_cmd = \"emit\"\n",
        );
        let miss_act_ex = DynamicExec::new(|cmd, _| {
            if cmd.contains("emit") {
                for tok in cmd.split_whitespace() {
                    if let Some(v) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT=") {
                        let _ = fs::write(v.trim_matches('\''), "action: Other\n");
                    }
                }
                return (0, String::new(), String::new());
            }
            (
                0,
                String::from("Reachable states: 4\nMax depth: 2\n"),
                String::new(),
            )
        });
        let r_act = run_formal_check(&dir, &opts(&dir, None, None, true, false), &miss_act_ex)?;
        assert!(!r_act.passed);

        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"t\"\nspec = \"formal/T.tla\"\nconfig = \"formal/T.cfg\"\n\
             driver_cmd = \"emit\"\nnegative_mutation = { find = \"missing_tok\", replace = \"bad\" }\n",
        );
        let miss_neg_ex = DynamicExec::new(|cmd, _| {
            if cmd.contains("emit") {
                for tok in cmd.split_whitespace() {
                    if let Some(v) = tok.strip_prefix("RATCHET_FORMAL_TRACE_OUT=") {
                        let _ = fs::write(v.trim_matches('\''), "action: A\n");
                    }
                }
                return (0, String::new(), String::new());
            }
            (
                0,
                String::from("Reachable states: 4\nMax depth: 2\n"),
                String::new(),
            )
        });
        let r_neg = run_formal_check(&dir, &opts(&dir, None, None, true, false), &miss_neg_ex)?;
        assert!(!r_neg.passed);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn four_wall_lean_aeneas_kani_and_target_dst_edges() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("wall-edges-1");
        let _ = fs::create_dir_all(dir.join("formal/lean"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));
        let _ = fs::write(dir.join("formal/lean/NoThm.lean"), "def x : Nat := 1\n");
        let _ = fs::write(
            dir.join("formal/lean/Thm.lean"),
            "theorem t1 : 1 = 1 := rfl\n",
        );
        let _ = fs::write(dir.join("formal/p.proof"), "theorem p : 1 = 1 := rfl\n");
        let _ = fs::write(
            dir.join("symbolic/src/lib.rs"),
            "#[kani::proof]\nfn k() { assert!(true); kani::cover!(true, \"c\"); }\n",
        );
        let _ = fs::write(
            dir.join("formal/target_dst.toml"),
            "command = \"sim\"\nseeds = 2\nreach_sites = [\"always:boot\"]\n",
        );
        let _ = fs::write(
            dir.join("formal/target_dst_str.toml"),
            "cmd = \"sim\"\nseeds = \"1..2\"\n",
        );
        let _ = fs::write(dir.join("formal/target_dst_def.toml"), "cmd = \"sim\"\n");
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ncharon_toolchain = \"nightly-custom\"\n\
             [[aeneas_model]]\nname = \"a_nosrc\"\nspec = \"formal/lean/Thm.lean\"\n\
             [[aeneas_model]]\nname = \"a_fail\"\naeneas_source = \"k.rs\"\naeneas_output = \"formal/lean/NoThm.lean\"\n\
             [[aeneas_model]]\nname = \"a_drift\"\naeneas_source = \"k.rs\"\naeneas_output = \"formal/lean/NoThm.lean\"\nprover_cmd = \"gen-drift\"\n\
             [[aeneas_model]]\nname = \"a_lean\"\naeneas_source = \"k.rs\"\naeneas_output = \"formal/lean/Thm.lean\"\nsources = [\"formal/lean/Thm.lean\"]\nprover_cmd = \"gen-match\"\n\
             [[lean_proof]]\nname = \"l_aeneas_fail\"\nspec = \"formal/lean/Thm.lean\"\naeneas_source = \"k.rs\"\naeneas_output = \"formal/lean/Thm.lean\"\n\
             [[lean_proof]]\nname = \"l_nothm\"\nspec = \"formal/lean/NoThm.lean\"\n\
             [[lean_proof]]\nname = \"l_proof_diff\"\nspec = \"formal/p.proof\"\ndifferential_cmd = \"fail-diff\"\n\
             [[lean_proof]]\nname = \"l_pkg_diff\"\nspec = \"formal/lean/Thm.lean\"\ndifferential_pkg = \"p\"\ndifferential_test = \"t\"\n\
             [[kani_model]]\nname = \"k_fail\"\nspec = \"symbolic/src/lib.rs\"\nsources = [\"symbolic/src/lib.rs\"]\n\
             [[model]]\nname = \"d1\"\nbackend = \"dst\"\nspec = \"formal/target_dst.toml\"\n\
             [[model]]\nname = \"d2\"\nbackend = \"dst\"\nspec = \"formal/target_dst_str.toml\"\n\
             [[model]]\nname = \"d3\"\nbackend = \"dst\"\nspec = \"formal/target_dst_def.toml\"\n",
        );
        let ex = DynamicExec::new(|cmd, _| {
            if cmd.contains("nextest") {
                return (1, String::new(), String::from("nextest diff failed"));
            }
            if cmd.contains("gen-drift") {
                return (0, String::new(), String::new());
            }
            if cmd.contains("gen-match") {
                for tok in cmd.split([';', ' ']) {
                    if let Some(v) = tok.strip_prefix("RATCHET_AENEAS_OUT_FILE=") {
                        let _ = fs::write(v.trim_matches('\''), "theorem t1 : 1 = 1 := rfl\n");
                    }
                }
                return (0, String::new(), String::new());
            }
            if cmd.contains("_AxiomCheck.lean") {
                return (
                    0,
                    String::from(
                        "noise\n'unclosed\n't1' : Nat\n't1' does not depend on any axioms\n",
                    ),
                    String::new(),
                );
            }
            if cmd.contains("lean") && !cmd.contains("RUSTUP_TOOLCHAIN") {
                return (0, String::new(), String::new());
            }
            if cmd.contains("sim") {
                return (0, String::from("RATCHET_REACH:boot:true\n"), String::new());
            }
            (1, String::new(), String::from("failed"))
        });
        let rep = run_formal_check(&dir, &opts(&dir, None, None, true, false), &ex)?;
        assert!(!rep.passed);
        assert!(rep.results.iter().any(|r| r.name == "a_lean" && r.passed));
        assert!(rep.results.iter().any(|r| r.name == "d1" && r.passed));
        let o_ext = opts(&dir, Some("d2"), Some("ext-dst"), true, false);
        let dst_ext = run_formal_check(&dir, &o_ext, &ex)?;
        assert!(!dst_ext.passed);
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn lean_axiom_failures_and_model_bite_prove_bite_edges()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("wall-edges-2");
        let _ = fs::create_dir_all(dir.join("formal/lean"));
        let _ = fs::write(
            dir.join("formal/lean/Thm.lean"),
            "theorem t1 : 1 = 1 := rfl\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[lean_proof]]\nname = \"l_pkg_diff\"\nspec = \"formal/lean/Thm.lean\"\ndifferential_pkg = \"p\"\ndifferential_test = \"t\"\n\
             [[aeneas_model]]\nname = \"a_def\"\naeneas_source = \"k.rs\"\naeneas_output = \"formal/lean/Thm.lean\"\n",
        );
        let ax_fail_ex = DynamicExec::new(|cmd, _| {
            if cmd.contains("_AxiomCheck.lean") || cmd.contains("RUSTUP_TOOLCHAIN") {
                (1, String::new(), String::from("ax err"))
            } else {
                (0, String::new(), String::new())
            }
        });
        let o_def = opts(&dir, Some("a_def"), None, true, false);
        let r_def = run_formal_check(&dir, &o_def, &ax_fail_ex)?;
        assert!(!r_def.passed);
        let o_lean = opts(&dir, Some("l_pkg_diff"), Some("custom-lean"), true, false);
        let r1 = run_formal_check(&dir, &o_lean, &ax_fail_ex)?;
        assert!(!r1.passed);
        let ax_miss_ex = DynamicExec::new(|_, _| (0, String::new(), String::new()));
        let r2 = run_formal_check(&dir, &o_lean, &ax_miss_ex)?;
        assert!(!r2.passed);
        let comp_fail_ex = DynamicExec::new(|_, _| (1, String::new(), String::from("compile err")));
        let r3 = run_formal_check(&dir, &o_lean, &comp_fail_ex)?;
        assert!(!r3.passed);

        let _ = fs::write(
            dir.join("formal/B.tla"),
            "Init == x = 0\nA == x' = 0\nNext == A\nInv == x = 0\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[model]]\nname = \"b\"\nbackend = \"tla\"\nspec = \"formal/B.tla\"\n",
        );
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"b\"\nfind = \"x' = 0\"\nreplace = \"x' = 1\"\nexpect_violation = \"Inv\"\n",
        );
        let b_ok = run_formal_check(&dir, &opts(&dir, None, None, true, true), &ax_miss_ex)?;
        assert!(b_ok.passed);
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"b\"\nfind = \"missing\"\nreplace = \"x\"\nexpect_violation = \"Inv\"\n",
        );
        let b_miss = run_formal_check(&dir, &opts(&dir, None, None, true, true), &ax_miss_ex)?;
        assert!(!b_miss.passed);
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"b\"\nreplace = { find = \"x' = 0\", replace = \"x' = 1\" }\nexpect_violation = \"WrongInv\"\n",
        );
        let b_wrong = run_formal_check(&dir, &opts(&dir, None, None, true, true), &ax_miss_ex)?;
        assert!(!b_wrong.passed);

        let _ = fs::write(
            dir.join("formal/dst_fail.toml"),
            "command = \"dst-fail\"\nseeds = \"1\"\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[model]]\nname = \"dst_fail\"\nbackend = \"dst\"\nspec = \"formal/dst_fail.toml\"\n",
        );
        let o_dst = opts(&dir, Some("dst_fail"), None, true, false);
        let dst_fail = run_formal_check(&dir, &o_dst, &comp_fail_ex)?;
        assert!(!dst_fail.passed);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn fix1_lean_multiline_axioms_and_malformed_lists_fail_closed() {
        let allowed: std::collections::BTreeSet<String> =
            ["Classical.choice", "propext", "Quot.sound"]
                .into_iter()
                .map(str::to_owned)
                .collect();
        let expected = vec![String::from("LongNamespace.t")];

        let wrapped_evil = "'LongNamespace.t' depends on axioms: [Classical.choice,\n custom_evil_axiom_one,\n custom_evil_axiom_two]\n";
        let err = super::parse_lean_axiom_output(wrapped_evil, &expected, &allowed);
        assert!(matches!(err, Err((UnknownReason::ForbiddenAxiom, _))));

        let wrapped_ok =
            "'LongNamespace.t' depends on axioms: [Classical.choice,\n propext,\n Quot.sound]\n";
        assert!(super::parse_lean_axiom_output(wrapped_ok, &expected, &allowed).is_ok());

        let unclosed_eof = "'LongNamespace.t' depends on axioms: [Classical.choice,\n propext\n";
        assert!(matches!(
            super::parse_lean_axiom_output(unclosed_eof, &expected, &allowed),
            Err((UnknownReason::ForbiddenAxiom, _))
        ));

        let unclosed_next = "'LongNamespace.t' depends on axioms: [Classical.choice,\n'Other.t' does not depend on any axioms\n";
        assert!(matches!(
            super::parse_lean_axiom_output(unclosed_next, &expected, &allowed),
            Err((UnknownReason::ForbiddenAxiom, _))
        ));

        let no_bracket = "'LongNamespace.t' depends on axioms: Classical.choice\n";
        assert!(matches!(
            super::parse_lean_axiom_output(no_bracket, &expected, &allowed),
            Err((UnknownReason::ForbiddenAxiom, _))
        ));

        let trailing_single = "'LongNamespace.t' depends on axioms: [propext] extra\n";
        assert!(matches!(
            super::parse_lean_axiom_output(trailing_single, &expected, &allowed),
            Err((UnknownReason::ForbiddenAxiom, _))
        ));

        let trailing_multi = "'LongNamespace.t' depends on axioms: [propext,\n Quot.sound] extra\n";
        assert!(matches!(
            super::parse_lean_axiom_output(trailing_multi, &expected, &allowed),
            Err((UnknownReason::ForbiddenAxiom, _))
        ));
    }

    #[test]
    fn fix2_kani_two_line_covers_summary_and_zero_harnesses_fail_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("kani-068-covers");
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));
        let _ = fs::write(
            dir.join("symbolic/src/lib.rs"),
            "#[kani::proof]\nfn verify_foo() { assert!(true); kani::cover!(true, \"ok\"); }\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[kani_model]]\nname = \"k\"\nspec = \"symbolic/src/lib.rs\"\n",
        );

        let fail_cases: [(&str, UnknownReason); 5] = [
            (
                "Checking harness verify_foo...\nRESULTS:\nCheck 5: verify_foo.cover.1\n  - Status: UNSATISFIED\nSUMMARY:\n ** 0 of 1 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\n",
                UnknownReason::IncompleteSpace,
            ),
            (
                "Check 5: verify_foo.cover.1\n - Status: UNREACHABLE\n",
                UnknownReason::IncompleteSpace,
            ),
            (
                "SUMMARY:\n ** 0 of 1 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\n",
                UnknownReason::IncompleteSpace,
            ),
            ("", UnknownReason::NoTrials),
            (
                "SUMMARY:\n ** 0 of 0 cover properties satisfied\nVERIFICATION:- SUCCESSFUL\n",
                UnknownReason::EmptyProperties,
            ),
        ];
        for (stdout, expected_reason) in fail_cases {
            let ex = StubExec {
                code: 0,
                stdout: stdout.to_owned(),
            };
            let rep = run_formal_check(&dir, &opts(&dir, None, None, true, false), &ex)?;
            assert!(!rep.passed, "expected failure for stdout={stdout:?}");
            assert!(matches!(
                rep.results[0].verdict,
                ProofVerdict::Unknown { reason, .. } if reason == expected_reason
            ));
        }

        let valid = StubExec {
            code: 0,
            stdout: String::from(
                "Checking harness verify_foo...\nRESULTS:\n\
                 Check 1: verify_foo.assertion.1\n  - Status: SUCCESS\n\n\
                 Check 2: verify_foo.cover.1\n  - Description: \"ok\"\n  - Status: SATISFIED\n\
                 SUMMARY:\n ** 1 of 1 cover properties satisfied\n\
                 VERIFICATION:- SUCCESSFUL\n",
            ),
        };
        let r_ok = run_formal_check(&dir, &opts(&dir, None, None, true, false), &valid)?;
        assert!(r_ok.passed);
        assert_eq!(r_ok.results[0].states_explored, 1);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn fix3_cache_key_tracks_manifest_model_and_prover_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("cache-key-fields");
        let _ = fs::create_dir_all(dir.join("formal"));
        let manifest_path = dir.join(MANIFEST_PATH);
        let _ = fs::write(&manifest_path, "version = 1\n");
        let fake_bin = dir.join("fake-tla");
        let _ = fs::write(&fake_bin, "v1");

        let mut meta = super::FormalMeta {
            tla_bin: fake_bin.to_string_lossy().into_owned(),
            ..super::FormalMeta::default()
        };
        let mf_raw =
            "[[tla_model]]\nname = \"m\"\nspec = \"formal/M.tla\"\nmode = \"exhaustive\"\n";
        let mut model = parse_manifest(mf_raw)?.models.remove(0);

        let k_base =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");

        model.theorems.push(String::from("thm_a"));
        let k_thm =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_base, k_thm);

        model.hazard_reachability.push(String::from("Haz"));
        let k_haz =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_thm, k_haz);

        model.required_actions.push(String::from("Act"));
        let k_act =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_haz, k_act);

        model.negative_mutation = Some(super::TextMutation {
            find: String::from("a"),
            replace: String::from("b"),
        });
        let k_neg =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_act, k_neg);

        model.mode = String::from("seeded");
        let k_mode =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_neg, k_mode);

        meta.tla_rs_version = String::from("v0.99.0");
        let k_meta =
            super::compute_cache_key(&dir, &manifest_path, &meta, &model, "", false, false, "1");
        assert_ne!(k_mode, k_meta);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn fix4_and_fix5_lean_char_lit_axiom_binding_scope_and_kani_utf8() {
        let lean_char_bypass = "def q : Char := '\"'\n\
            def sq : Char := '\\''\n\
            def bs : Char := '\\\\'\n\
            def hx : Char := '\\x22'\n\
            def hu : Char := '\\u0022'\n\
            def bad_hx := '\\x'\n\
            def prime' := 1\n\
            def empty := ''\n\
            def nl := '\\\n'\n\
            def bad_q := 'ab\n\
            theorem sneaky : True := by sorry\n";
        let stripped = strip_lean_comments(lean_char_bypass);
        assert!(stripped.contains("sorry"), "stripped={stripped}");
        let char_findings = super::scan_lean_audit_escapes("c.lean", lean_char_bypass);
        assert!(char_findings.iter().any(|(_, m)| m.contains("sorry")));

        let axiom_variants = "noncomputable axiom a1 : Prop\n\
            @[simp] axiom a2 : Prop\n\
            private  axiom a3 : Prop\n\
            axiom\ta4 : Prop\n\
            axiom\n  a5 : Prop\n";
        let ax_findings = super::scan_lean_audit_escapes("ax.lean", axiom_variants);
        assert_eq!(ax_findings.len(), 5, "ax_findings={ax_findings:?}");

        let dir = temp_dir("binding-section-scope");
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n\
             ## Intro\n\
             - Mirrors: `fake_before.rs`\n\
             - Synced: `0000000`\n\n\
             ## Formal verification\n\
             ```markdown\n\
             - Mirrors: `fenced_backtick.rs`\n\
             - Synced: `1111111`\n\
             ```\n\
             ~~~markdown\n\
             - Mirrors: `fenced_tilde.rs`\n\
             - Synced: `2222222`\n\
             ~~~\n\
             - Mirrors: `real.rs`\n\
             - Synced: `abcdef1`\n\
             - Synced: `9999999`\n\n\
             ## Documents\n\
             - Mirrors: `spoof_after.rs`\n\
             - Synced: `8888888`\n\n\
             # Appendix\n\
             - Mirrors: `spoof_h1.rs`\n",
        );
        let mut bfindings = Vec::new();
        let (mirrors, synced) = super::parse_binding_formal_meta(&dir, &mut bfindings);
        assert!(bfindings.is_empty(), "bfindings={bfindings:?}");
        assert_eq!(mirrors.len(), 1);
        assert!(mirrors.contains("real.rs"));
        assert_eq!(synced.as_deref(), Some("abcdef1"));
        let _ = fs::remove_dir_all(&dir);

        let mut kani_utf8_findings = Vec::new();
        super::audit_kani_file(
            "utf8.rs",
            "#[kani::proof]\nfn unclosed_utf8() { let _x = 1; €",
            &mut kani_utf8_findings,
        );
        assert_eq!(kani_utf8_findings.len(), 2);

        let resolved_rel = super::resolve_formal_root(Path::new("."));
        assert!(resolved_rel.is_absolute());
    }

    #[test]
    fn fix7_tla_stderr_warning_does_not_false_match_expect_violation()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("tla-warning-exact");
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::write(
            dir.join("formal/M.tla"),
            "---- MODULE M ----\nInit == x = 0\nNext == x' = x + 1\nBoundedCount == x <= 1\nHaz == x = 1\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/M.cfg"),
            "INIT Init\nNEXT Next\nINVARIANT BoundedCount\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[meta]\ntla_bin = \"ftla\"\n[[tla_model]]\nname = \"m\"\nspec = \"formal/M.tla\"\nconfig = \"formal/M.cfg\"\nhazard_reachability = [\"Haz\"]\n",
        );
        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"m\"\nfind = \"x <= 1\"\nreplace = \"x < 0\"\nexpect_violation = \"TypeOK\"\n",
        );

        let tla_with_warning = DynamicExec::new(|cmd, _| {
            for part in cmd.split('\'') {
                if part.ends_with("M.tla")
                    && let Ok(body) = fs::read_to_string(part)
                {
                    if body.contains("NotHaz") {
                        return (
                            1,
                            String::from("Invariant 0 (NotHaz) violated!\n"),
                            String::from(
                                "Warning: No invariants matched. Name one with an Inv or TypeOK prefix.\n",
                            ),
                        );
                    }
                    if body.contains("x < 0") {
                        return (
                            1,
                            String::from("Invariant 0 (BoundedCount) violated!\n"),
                            String::from(
                                "Warning: No invariants matched. Name one with an Inv or TypeOK prefix.\n",
                            ),
                        );
                    }
                }
            }
            (
                0,
                String::from("Reachable states: 4\nMax depth: 2\n"),
                String::new(),
            )
        });

        let check_opts = opts(&dir, None, None, true, false);
        let r_wrong = run_formal_check(&dir, &check_opts, &tla_with_warning)?;
        assert!(!r_wrong.passed);
        assert_eq!(
            r_wrong.results[0].violated_invariant.as_deref(),
            Some("model_bite_survived")
        );

        let _ = fs::write(
            dir.join(MODEL_BITES_PATH),
            "[[model_bite]]\nmodel = \"m\"\nfind = \"x <= 1\"\nreplace = \"x < 0\"\nexpect_violation = \"BoundedCount\"\n",
        );
        let r_right = run_formal_check(&dir, &check_opts, &tla_with_warning)?;
        assert!(r_right.passed);

        let haz_warning_only = DynamicExec::new(|cmd, _| {
            for part in cmd.split('\'') {
                if part.ends_with("M.tla")
                    && let Ok(body) = fs::read_to_string(part)
                    && body.contains("NotHaz")
                {
                    return (
                        1,
                        String::from(
                            "Invariant check (non-numeric) skipped\n\
                             Invariant summary ok.\n\
                             Invariant 0 (OtherInv) violated!\n",
                        ),
                        String::from("Warning: predicate NotHaz unchecked\n"),
                    );
                }
            }
            (
                0,
                String::from("Reachable states: 4\nMax depth: 2\n"),
                String::new(),
            )
        });
        let r_haz_fail = run_formal_check(&dir, &check_opts, &haz_warning_only)?;
        assert!(!r_haz_fail.passed);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn formal_parser_and_lexer_false_paths_are_covered() {
        assert_eq!(
            super::parse_backticked_items("`   ` `one`"),
            vec![String::from("one")]
        );

        let stripped =
            super::strip_rust_cfg_test_blocks("#[cfg(test)]  mod spaced {}\npub fn kept() {}\n");
        assert!(stripped.contains("kept"));
        assert!(!stripped.contains("spaced"));

        assert!(super::extract_violated_tla_invariants("Invariant 0 (   ) violated!\n").is_empty());
        assert!(
            super::extract_violated_tla_invariants("Invariant two words is violated!\n").is_empty()
        );

        let actions = super::observed_scenario_actions("action: !\naction: Good\n");
        assert_eq!(actions.len(), 1);
        assert!(actions.contains("Good"));

        let cover =
            super::parse_kani_cover_output("Check 1: foo.cover.1\n  - Status: UNDETERMINED\n");
        assert_eq!(cover.unsatisfied.len(), 0);
        assert_eq!(cover.check_satisfied, 0);
    }

    #[test]
    fn formal_audit_and_kani_fs_false_paths_are_covered() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = temp_dir("formal-false-paths");
        let _ = fs::create_dir_all(dir.join("quality/bites.d"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("formal"));
        let _ = fs::create_dir_all(dir.join("symbolic/src"));
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "## Formal verification\n- Mirrors: none\n- Synced: `1234567`\n",
        );
        let _ = fs::write(
            dir.join("quality/bites.d/mixed.toml"),
            "[[bite]]\nname = \"\"\ngate = \"formal\"\n\
             [[bite]]\nname = \"lint_only\"\ngate = \"lint\"\n\
             [[bite]]\nname = \"formal_ok\"\ngate = \"formal\"\n",
        );
        let mut findings = Vec::new();
        let (has_bites, bite_names) = super::load_quality_formal_bites(&dir, &mut findings);
        assert!(has_bites);
        assert_eq!(bite_names.len(), 1);
        assert!(bite_names.contains("formal_ok"));

        let _ = fs::write(dir.join("src/README.md"), "not rust\n");
        let _ = fs::write(dir.join("src/good.rs"), "pub fn ok() {}\n");
        let mut rs_files = Vec::new();
        super::walk_rs_files(&dir, &dir.join("src"), &mut rs_files);
        assert_eq!(rs_files.len(), 1);
        let unrelated_root = dir.join("other_root");
        let mut outside_files = Vec::new();
        super::walk_rs_files(&unrelated_root, &dir.join("src"), &mut outside_files);
        assert_eq!(outside_files.len(), 0);

        let bad_utf8_rs = dir.join("symbolic/src/bad_utf8.rs");
        let _ = fs::write(&bad_utf8_rs, [0xff, 0xfe]);
        let mut kani_findings = Vec::new();
        super::audit_kani_targets(&dir, &[], &[bad_utf8_rs], &mut kani_findings);
        assert_eq!(kani_findings.len(), 0);

        let _ = fs::write(
            dir.join("formal/M.tla"),
            "---- MODULE M ----\nInit == x = 0\nNext == x' = 0\nInv == x = 0\n====\n",
        );
        let _ = fs::write(
            dir.join("formal/m.toml"),
            "[init]\nx = 0\n[[action]]\nname = \"a\"\nguard = \"true\"\nupdates = [\"x = 0\"]\n[[invariant]]\nname = \"ok\"\nexpr = \"x == 0\"\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[tla_model]]\nname = \"no_cfg\"\nspec = \"formal/M.tla\"\n\
             [[model]]\nname = \"sm_toml\"\nbackend = \"tla\"\nspec = \"formal/m.toml\"\n",
        );
        let noop = StubExec {
            code: 0,
            stdout: String::new(),
        };
        let audit_rep = run_formal_audit(&dir, &AuditOptions::default(), &noop);
        assert!(!audit_rep.passed);

        let mut empty_spec_model =
            parse_manifest("[[tla_model]]\nname = \"empty_spec\"\nspec = \"formal/M.tla\"\n")?
                .models
                .remove(0);
        empty_spec_model.spec.clear();
        let mut decl_findings = Vec::new();
        let (decl_files, _) = super::collect_declared_files_and_mirrors(
            &dir,
            &[empty_spec_model],
            false,
            &std::collections::BTreeSet::new(),
            &mut decl_findings,
        );
        assert!(decl_files.is_empty());

        let _ = fs::write(
            dir.join("symbolic/src/lib.rs"),
            "#[kani::proof]\nfn verify_ok() { assert!(true); kani::cover!(true, \"ok\"); }\n",
        );
        let _ = fs::write(
            dir.join(MANIFEST_PATH),
            "[[kani_model]]\nname = \"k_miss_src\"\nspec = \"symbolic/src/lib.rs\"\nsources = [\"symbolic/src/missing.rs\"]\n",
        );
        let kani_ok = StubExec {
            code: 0,
            stdout: String::from(
                "Check 1: verify_ok.cover.1\n  - Status: SATISFIED\n\
                 SUMMARY:\n ** 1 of 1 cover properties satisfied\n\
                 VERIFICATION:- SUCCESSFUL\n",
            ),
        };
        let kani_rep = run_formal_check(&dir, &opts(&dir, None, None, true, false), &kani_ok)?;
        assert!(kani_rep.passed);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn reads_formal_mirrors_and_synced_from_ratchet_toml_without_binding() {
        let dir = temp_dir("formal-single-source");
        let _ = fs::write(
            dir.join("ratchet.toml"),
            "[project]\nname = \"f\"\nschema_version = 1\n[[formal]]\nname = \"a\"\ntool = \"tlc\"\nspec = \"formal/a.tla\"\ncommand = \"just formal\"\nsynced = \"deadbeef\"\n[[formal]]\nname = \"b\"\ntool = \"tlc\"\nspec = \"formal/b.tla\"\ncommand = \"just formal\"\nmirrors = [\"src/state.rs\"]\n",
        );
        let mut findings = Vec::new();
        let (mirrors, synced) = super::audit::parse_binding_formal_meta(&dir, &mut findings);
        assert_eq!(findings.len(), 0);
        assert!(mirrors.contains("formal/a.tla"));
        assert!(mirrors.contains("src/state.rs"));
        assert_eq!(synced.as_deref(), Some("deadbeef"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formal_audit_flags_lean_tautologies_one_sided_kani_and_panic_only_fuzz() {
        let escapes = super::lean::scan_lean_audit_escapes(
            "T.lean",
            "theorem a : 1 = 1 := rfl\n\
private lemma b : 1 = 1 := by rfl\n\
theorem c : 1 = 1 := of_decide_eq_true (by decide)\n\
have hq : 1 = 1 := rfl\n\
theorem d : 1 = 1 := other_thm\n\
theorem e : Nat := 1\n\
theorem sig_only : Nat\n",
        );
        assert!(
            escapes
                .iter()
                .any(|(_, m)| m.contains("T.lean:1:") && m.contains("'rfl'"))
        );
        assert!(
            escapes
                .iter()
                .any(|(_, m)| m.contains("T.lean:2:") && m.contains("'rfl'"))
        );
        assert!(!escapes.iter().any(|(_, m)| m.contains("of_decide_eq_true")));
        assert!(!escapes.iter().any(|(_, m)| m.contains("T.lean:4:")));
        assert!(
            escapes
                .iter()
                .any(|(_, m)| m.contains("trivial Lean theorem alias"))
        );

        let dir = temp_dir("fuzz-audit");
        let _ = fs::create_dir_all(dir.join("fuzz/fuzz_targets"));
        let bad = dir.join("fuzz/fuzz_targets/bad.rs");
        let good = dir.join("fuzz/fuzz_targets/good.rs");
        let _ = fs::write(&bad, "fuzz_target!(|data: &[u8]| { let _ = data; });\n");
        let _ = fs::write(
            &good,
            "fuzz_target!(|data: &[u8]| { assert!(!data.is_empty()); });\n",
        );
        let mut findings = Vec::new();
        let missing = dir.join("fuzz/fuzz_targets/missing.rs");
        super::audit::audit_fuzz_targets(
            &dir,
            &[
                bad,
                good,
                missing,
                PathBuf::from("fuzz/fuzz_targets/bad.rs"),
            ],
            &mut findings,
        );
        assert!(findings.iter().any(|f| f.check == "fuzz-panic-only"));
        let _ = fs::remove_dir_all(&dir);
    }
}

//! Run one generated program through the Linux grace-ordering audit with and without LLVM optimization.
#![cfg(target_os = "linux")]
#![expect(
    clippy::tests_outside_test_module,
    reason = "integration test crates place test functions at crate root"
)]

use inkwell::context::Context;
use inkwell::targets::{CodeModel, FileType, InitializationConfig, RelocMode, Target};
use opalescent::build_system::targets::TargetTriple;
use opalescent::codegen::optimization::{OptimizationLevel, apply_optimization_passes};
use opalescent::compiler::{compile_to_module, emit_object_file};
use std::path::Path;
use std::process::Command;

/// Audit the actual worker thunk and its owning scheduler, not just the exit status.
#[test]
fn generated_threaded_worker_observes_late_task_group_grace() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source_path = root.join("test-projects/async-threaded-grace/src/main.op");
    let source = std::fs::read_to_string(&source_path).expect("read grace fixture");
    let scratch = tempfile::tempdir().expect("grace object workspace");
    let context = Context::create();
    let module = compile_to_module(&context, &source_path, &source).expect("compile grace fixture");
    // The normal object emission path lowers the async frames in place.
    // Optimize the already-lowered program, not the suspension markers.
    emit_object_file(
        &module,
        &scratch.path().join("lowered.o"),
        &TargetTriple::host(),
    )
    .expect("lower async frames");

    Target::initialize_native(&InitializationConfig::default()).expect("initialize LLVM host");
    let triple = module.get_triple();
    let target = Target::from_triple(&triple).expect("find LLVM host");
    let unoptimized = scratch.path().join("unoptimized.o");
    let optimized = scratch.path().join("optimized.o");
    for (path, level, pipeline) in [
        (
            &unoptimized,
            inkwell::OptimizationLevel::None,
            OptimizationLevel::Debug,
        ),
        (
            &optimized,
            inkwell::OptimizationLevel::Aggressive,
            OptimizationLevel::Release,
        ),
    ] {
        apply_optimization_passes(&module, pipeline);
        module.verify().expect("verify lowered grace fixture");
        target
            .create_target_machine(
                &triple,
                "generic",
                "",
                level,
                RelocMode::Default,
                CodeModel::Default,
            )
            .expect("create LLVM host target machine")
            .write_to_file(&module, FileType::Object, path)
            .expect("emit grace fixture object");
    }

    // Leave room for all per-step deadlines before the aggregate watchdog.
    let status = Command::new("timeout")
        .args(["--verbose", "--kill-after=2s", "240s", "bash"])
        .arg(root.join("scripts/async_worker_grace.sh"))
        .args([unoptimized, optimized])
        .env("OPAL_COMPILER", env!("CARGO_BIN_EXE_opalescent"))
        .status()
        .expect("run separately linked grace audit");
    assert!(status.success(), "grace audit failed: {status}");
}

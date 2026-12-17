#![allow(
    clippy::all,
    clippy::match_same_arms,
    clippy::too_many_lines,
    reason = "runtime return mapping is intentionally explicit and grouped by API surface"
)]
extern crate alloc;

use crate::ast::Expr;
use crate::codegen::expressions::CodegenEnv;
use crate::numeric_conversions::numeric_conversion_spec;
use crate::type_system::types::CoreType;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::types::BasicTypeEnum;

/// Infer semantic success type for values bound by `guard ... into`.
pub(in crate::codegen) fn infer_guard_success_core_type<'context>(
    codegen: &crate::codegen::context::CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    expression: &Expr,
    success_value_type: BasicTypeEnum<'context>,
) -> CoreType {
    let expression = crate::codegen::reuse::allocation_root(expression);
    // LLVM erases strings, arrays and nominal managed values to pointers.
    // Only the promise signature can select the matching destructor here.
    if matches!(
        expression,
        Expr::Unary {
            operator: crate::ast::UnaryOp::Await,
            ..
        }
    ) {
        return super::inference::producer_types(codegen, env, expression)
            .and_then(|types| types.into_iter().next())
            .unwrap_or(CoreType::Unit);
    }
    let Expr::Call { ref callee, .. } = *expression else {
        return llvm_return_type_to_core_type(Some(success_value_type)).unwrap_or(CoreType::Int64);
    };
    // Preserve the concrete destructor even for an ignored success. The
    // pointer ABI alone cannot distinguish a string from a managed array.
    if let Some(ty) = super::inference::producer_types(codegen, env, expression)
        .and_then(|types| types.into_iter().next())
    {
        if matches!(*callee.direct_callee(), Expr::Identifier { ref name, .. } if env.shadows_import(name))
            || crate::type_system::async_types::outcome(&ty).is_some()
            || crate::codegen::binding_store::inline_fields(&ty).is_some()
            || (crate::codegen::binding_store::binding_requires_rc_cleanup(codegen, &ty)
                && ty != CoreType::String)
        {
            return ty;
        }
    }
    let Expr::Identifier { ref name, .. } = *callee.as_ref() else {
        return llvm_return_type_to_core_type(Some(success_value_type)).unwrap_or(CoreType::Int64);
    };

    if let Some(runtime_name) = env.imported_functions.get(name) {
        if let Some(core_type) = known_guard_success_type(runtime_name.as_str()) {
            return core_type;
        }
    }
    if let Some(core_type) = known_guard_success_type(name) {
        return core_type;
    }

    llvm_return_type_to_core_type(Some(success_value_type)).unwrap_or(CoreType::Int64)
}

fn numeric_conversion_destination_core_type(name: &str) -> Option<CoreType> {
    let spec = numeric_conversion_spec(name)?;
    numeric_type_name_to_core_type(spec.destination)
}

fn numeric_type_name_to_core_type(name: &str) -> Option<CoreType> {
    match name {
        "int8" => Some(CoreType::Int8),
        "int16" => Some(CoreType::Int16),
        "int32" => Some(CoreType::Int32),
        "int64" => Some(CoreType::Int64),
        "uint8" => Some(CoreType::UInt8),
        "uint16" => Some(CoreType::UInt16),
        "uint32" => Some(CoreType::UInt32),
        "uint64" => Some(CoreType::UInt64),
        "float32" => Some(CoreType::Float32),
        "float64" => Some(CoreType::Float64),
        _ => None,
    }
}

/// Map known runtime functions to language-level return `CoreType`.
pub(super) fn known_runtime_return_type(name: &str) -> Option<CoreType> {
    if let Some(helper) = crate::standard_helpers::lookup_native(name) {
        return Some(helper.result.core());
    }
    if let Some(destination_type) = numeric_conversion_destination_core_type(name) {
        return Some(destination_type);
    }

    match name {
        "string_builder_new" => Some(CoreType::Generic {
            name: String::from("StringBuilder"),
            type_args: Vec::new(),
        }),
        "take_input"
        | "path_to_string"
        | "bytes_to_hex"
        | "path_file_name"
        | "path_file_extension"
        | "read_text_sync"
        | "read_first_line_sync"
        | "string_builder_finish"
        | "string_join"
        | "string_trim_whitespace"
        | "string_take_prefix"
        | "string_take_suffix"
        | "string_extract_range"
        | "string_insert_at"
        | "string_delete_range"
        | "string_replace_range"
        | "get_environment_variable"
        | "get_environment_variable_or" => Some(CoreType::String),
        "string_find_index_or"
        | "string_find_last_index_of_text"
        | "terminal_text_cell_width"
        | "error_suppressed_length" => Some(CoreType::Int64),
        "monotonic_timer_arm" | "monotonic_timer_disarm" | "monotonic_timer_generation" => {
            Some(CoreType::UInt64)
        }
        "string_split_lines" => Some(CoreType::Array(alloc::boxed::Box::new(CoreType::String))),
        "error_cause" | "error_suppressed_at" => Some(CoreType::Generic {
            name: String::from("Error"),
            type_args: Vec::new(),
        }),
        "error_attachment_truncation" => Some(CoreType::Generic {
            name: String::from("ErrorAttachmentTruncation"),
            type_args: Vec::new(),
        }),
        "system_wait_set_new" => Some(CoreType::Generic {
            name: String::from("SystemWaitSet"),
            type_args: Vec::new(),
        }),
        "system_wait_set_register" => Some(CoreType::Generic {
            name: String::from("SystemWaitRegistration"),
            type_args: Vec::new(),
        }),
        "system_wait_set_register_owned" => Some(CoreType::Generic {
            name: String::from("SystemOwnedWaitRegistration"),
            type_args: Vec::new(),
        }),
        "system_wait_set_wait_sync" => Some(CoreType::Generic {
            name: String::from("SystemWaitWake"),
            type_args: Vec::new(),
        }),
        "cancellation_source_new" => Some(CoreType::Generic {
            name: String::from("CancellationSource"),
            type_args: Vec::new(),
        }),
        "cancellation_token" => Some(CoreType::Generic {
            name: String::from("CancellationToken"),
            type_args: Vec::new(),
        }),
        "monotonic_timer_new" => Some(CoreType::Generic {
            name: String::from("MonotonicTimer"),
            type_args: Vec::new(),
        }),
        "monotonic_timer_readiness_source" | "process_control_readiness_source" => {
            Some(CoreType::Generic {
                name: String::from("SystemReadinessSource"),
                type_args: Vec::new(),
            })
        }
        "monotonic_timer_deadline" | "monotonic_clock_now" => Some(CoreType::Generic {
            name: String::from("MonotonicDeadline"),
            type_args: Vec::new(),
        }),
        "process_control_source_new" => Some(CoreType::Generic {
            name: String::from("ProcessControlSource"),
            type_args: Vec::new(),
        }),
        "process_control_poll" => Some(CoreType::Generic {
            name: String::from("ProcessControlPollResult"),
            type_args: Vec::new(),
        }),
        "terminal_session_pause_sync" => Some(CoreType::Generic {
            name: String::from("TerminalPauseResult"),
            type_args: Vec::new(),
        }),
        "terminal_chord_sequence_single" | "terminal_chord_sequence_append" => {
            Some(CoreType::Generic {
                name: String::from("TerminalChordSequence"),
                type_args: Vec::new(),
            })
        }
        "terminal_chord_router_new" => Some(CoreType::Generic {
            name: String::from("TerminalChordRouter"),
            type_args: Vec::new(),
        }),
        "terminal_chord_router_register" => Some(CoreType::Generic {
            name: String::from("TerminalChordBindingId"),
            type_args: Vec::new(),
        }),
        "terminal_chord_router_process" | "terminal_chord_router_expire_sync" => {
            Some(CoreType::Generic {
                name: String::from("TerminalChordRouterOutput"),
                type_args: Vec::new(),
            })
        }
        "terminal_chord_router_reset" => Some(CoreType::Generic {
            name: String::from("TerminalChordReleasedInput"),
            type_args: Vec::new(),
        }),
        "terminal_pause_events_at"
        | "terminal_session_read_event_sync"
        | "terminal_chord_released_input_at" => Some(CoreType::Generic {
            name: String::from("TerminalInputEvent"),
            type_args: Vec::new(),
        }),
        "terminal_session_open_sync" => Some(CoreType::Generic {
            name: String::from("TerminalSession"),
            type_args: Vec::new(),
        }),
        "terminal_session_size_sync" => Some(CoreType::Generic {
            name: String::from("TerminalSize"),
            type_args: Vec::new(),
        }),
        "terminal_session_capabilities" => Some(CoreType::Generic {
            name: String::from("TerminalCapabilities"),
            type_args: Vec::new(),
        }),
        "terminal_chord_modifiers" => Some(CoreType::Generic {
            name: String::from("TerminalChordModifiers"),
            type_args: Vec::new(),
        }),
        "terminal_chord_new" | "terminal_chord_with_lock_modifier_mask" => {
            Some(CoreType::Generic {
                name: String::from("TerminalChord"),
                type_args: Vec::new(),
            })
        }
        "random_int8" => Some(CoreType::Int8),
        "random_int16" => Some(CoreType::Int16),
        "random_int32" | "bytes_length" => Some(CoreType::Int32),
        "random_int64" | "bytes_count" => Some(CoreType::Int64),
        "random_uint8" => Some(CoreType::UInt8),
        "random_uint16" => Some(CoreType::UInt16),
        "random_uint32" => Some(CoreType::UInt32),
        "random_uint64" => Some(CoreType::UInt64),
        "string_to_int8" => Some(CoreType::Generic {
            name: String::from("ParseResultI8"),
            type_args: Vec::new(),
        }),
        "string_to_int16" => Some(CoreType::Generic {
            name: String::from("ParseResultI16"),
            type_args: Vec::new(),
        }),
        "string_to_int32" => Some(CoreType::Generic {
            name: String::from("ParseResultI32"),
            type_args: Vec::new(),
        }),
        "string_to_int64" => Some(CoreType::Generic {
            name: String::from("ParseResultI64"),
            type_args: Vec::new(),
        }),
        "string_to_uint8" => Some(CoreType::Generic {
            name: String::from("ParseResultU8"),
            type_args: Vec::new(),
        }),
        "string_to_uint16" => Some(CoreType::Generic {
            name: String::from("ParseResultU16"),
            type_args: Vec::new(),
        }),
        "string_to_uint32" => Some(CoreType::Generic {
            name: String::from("ParseResultU32"),
            type_args: Vec::new(),
        }),
        "string_to_uint64" => Some(CoreType::Generic {
            name: String::from("ParseResultU64"),
            type_args: Vec::new(),
        }),
        "string_to_float32" => Some(CoreType::Generic {
            name: String::from("ParseResultF32"),
            type_args: Vec::new(),
        }),
        "string_to_float64" => Some(CoreType::Generic {
            name: String::from("ParseResultF64"),
            type_args: Vec::new(),
        }),
        "bytes_new" | "bytes_concatenate" | "bytes_from_hex" | "bytes_slice" => {
            Some(CoreType::Generic {
                name: String::from("Bytes"),
                type_args: Vec::new(),
            })
        }
        "path_from"
        | "join_path_components"
        | "path_parent_directory"
        | "normalize_path"
        | "absolute_path_sync"
        | "current_working_directory_sync"
        | "current_executable_path_sync"
        | "current_executable_directory_sync" => Some(CoreType::Generic {
            name: String::from("FilesystemPath"),
            type_args: Vec::new(),
        }),
        "read_contents_sync" | "read_bytes_at_offset_sync" => Some(CoreType::Generic {
            name: String::from("Bytes"),
            type_args: Vec::new(),
        }),
        "stdout_writer" => Some(CoreType::Generic {
            name: String::from("StdoutWriter"),
            type_args: Vec::new(),
        }),
        "stdout_terminal" => Some(CoreType::Generic {
            name: String::from("StdoutTerminal"),
            type_args: Vec::new(),
        }),
        "terminal_supports_ansi"
        | "terminal_diagnostic_was_truncated"
        | "terminal_diagnostics_was_truncated" => Some(CoreType::Boolean),
        "frame_clock_new" => Some(CoreType::Generic {
            name: String::from("FrameClock"),
            type_args: Vec::new(),
        }),
        "read_lines_sync" => Some(CoreType::Array(alloc::boxed::Box::new(CoreType::String))),
        "print_text_sync"
        | "flush_standard_output_sync"
        | "sleep_ms_sync"
        | "frame_clock_wait_next_sync"
        | "set_current_working_directory_sync"
        | "exit_process"
        | "system_wait_set_remove"
        | "system_owned_wait_registration_retarget"
        | "system_owned_wait_registration_remove"
        | "cancellation_request"
        | "process_control_acknowledge_suspend"
        | "process_control_resume_application"
        | "terminal_clear_screen_on_sync"
        | "terminal_move_cursor_on_sync"
        | "terminal_draw_rows_sync"
        | "terminal_clear_screen_sync"
        | "terminal_move_cursor_sync"
        | "terminal_session_write_sync"
        | "terminal_session_write_diagnostic_sync"
        | "terminal_session_flush_sync"
        | "terminal_session_clear_screen_sync"
        | "terminal_session_move_cursor_sync"
        | "terminal_session_draw_rows_sync"
        | "terminal_session_bell_sync"
        | "terminal_session_set_cursor_visible_sync"
        | "terminal_session_set_cursor_shape_sync"
        | "terminal_session_resume_sync"
        | "write_contents_sync"
        | "write_text_sync"
        | "write_contents_atomic_sync"
        | "write_text_atomic_sync"
        | "append_contents_sync"
        | "append_text_sync"
        | "write_bytes_at_offset_sync"
        | "create_file_sync"
        | "delete_file_sync"
        | "copy_file_sync"
        | "move_path_sync"
        | "create_directory_sync"
        | "create_directory_recursive_sync"
        | "delete_directory_sync"
        | "delete_directory_recursive_sync" => Some(CoreType::Unit),
        "path_exists_sync"
        | "is_file_sync"
        | "is_file_nofollow_sync"
        | "is_directory_sync"
        | "is_directory_nofollow_sync"
        | "string_is_blank"
        | "environment_variable_exists" => Some(CoreType::Boolean),
        "read_metadata_sync" | "read_metadata_nofollow_sync" => Some(CoreType::Generic {
            name: String::from("FileMetadata"),
            type_args: Vec::new(),
        }),
        "list_directory_sync" => Some(CoreType::Array(alloc::boxed::Box::new(CoreType::Generic {
            name: String::from("FilesystemPath"),
            type_args: Vec::new(),
        }))),
        _ => None,
    }
}

/// Map known runtime result wrappers to the success type produced by `guard`.
pub(super) fn known_guard_success_type(name: &str) -> Option<CoreType> {
    if let Some(helper) = crate::standard_helpers::lookup_native(name) {
        return Some(helper.result.core());
    }
    if let Some(destination_type) = numeric_conversion_destination_core_type(name) {
        return Some(destination_type);
    }

    match name {
        "string_find_last_index_of_text"
        | "string_find_index_or"
        | "terminal_text_cell_width"
        | "error_suppressed_length" => Some(CoreType::Int64),
        "monotonic_timer_arm" | "monotonic_timer_disarm" => Some(CoreType::UInt64),
        "string_split_lines" => Some(CoreType::Array(alloc::boxed::Box::new(CoreType::String))),
        "error_cause" | "error_suppressed_at" => Some(CoreType::Generic {
            name: String::from("Error"),
            type_args: Vec::new(),
        }),
        "error_attachment_truncation" => Some(CoreType::Generic {
            name: String::from("ErrorAttachmentTruncation"),
            type_args: Vec::new(),
        }),
        "system_wait_set_new" => Some(CoreType::Generic {
            name: String::from("SystemWaitSet"),
            type_args: Vec::new(),
        }),
        "system_wait_set_register" => Some(CoreType::Generic {
            name: String::from("SystemWaitRegistration"),
            type_args: Vec::new(),
        }),
        "system_wait_set_register_owned" => Some(CoreType::Generic {
            name: String::from("SystemOwnedWaitRegistration"),
            type_args: Vec::new(),
        }),
        "system_wait_set_wait_sync" => Some(CoreType::Generic {
            name: String::from("SystemWaitWake"),
            type_args: Vec::new(),
        }),
        "cancellation_source_new" => Some(CoreType::Generic {
            name: String::from("CancellationSource"),
            type_args: Vec::new(),
        }),
        "monotonic_timer_new" => Some(CoreType::Generic {
            name: String::from("MonotonicTimer"),
            type_args: Vec::new(),
        }),
        "monotonic_timer_deadline" | "monotonic_clock_now" => Some(CoreType::Generic {
            name: String::from("MonotonicDeadline"),
            type_args: Vec::new(),
        }),
        "process_control_source_new" => Some(CoreType::Generic {
            name: String::from("ProcessControlSource"),
            type_args: Vec::new(),
        }),
        "process_control_poll" => Some(CoreType::Generic {
            name: String::from("ProcessControlPollResult"),
            type_args: Vec::new(),
        }),
        "terminal_session_pause_sync" => Some(CoreType::Generic {
            name: String::from("TerminalPauseResult"),
            type_args: Vec::new(),
        }),
        "terminal_chord_sequence_single" | "terminal_chord_sequence_append" => {
            Some(CoreType::Generic {
                name: String::from("TerminalChordSequence"),
                type_args: Vec::new(),
            })
        }
        "terminal_chord_router_new" => Some(CoreType::Generic {
            name: String::from("TerminalChordRouter"),
            type_args: Vec::new(),
        }),
        "terminal_chord_router_register" => Some(CoreType::Generic {
            name: String::from("TerminalChordBindingId"),
            type_args: Vec::new(),
        }),
        "terminal_chord_router_process" | "terminal_chord_router_expire_sync" => {
            Some(CoreType::Generic {
                name: String::from("TerminalChordRouterOutput"),
                type_args: Vec::new(),
            })
        }
        "terminal_chord_router_reset" => Some(CoreType::Generic {
            name: String::from("TerminalChordReleasedInput"),
            type_args: Vec::new(),
        }),
        "terminal_pause_events_at"
        | "terminal_session_read_event_sync"
        | "terminal_chord_released_input_at" => Some(CoreType::Generic {
            name: String::from("TerminalInputEvent"),
            type_args: Vec::new(),
        }),
        "terminal_session_open_sync" => Some(CoreType::Generic {
            name: String::from("TerminalSession"),
            type_args: Vec::new(),
        }),
        "terminal_session_size_sync" => Some(CoreType::Generic {
            name: String::from("TerminalSize"),
            type_args: Vec::new(),
        }),
        "terminal_session_capabilities" => Some(CoreType::Generic {
            name: String::from("TerminalCapabilities"),
            type_args: Vec::new(),
        }),
        "terminal_chord_modifiers" => Some(CoreType::Generic {
            name: String::from("TerminalChordModifiers"),
            type_args: Vec::new(),
        }),
        "terminal_chord_new" | "terminal_chord_with_lock_modifier_mask" => {
            Some(CoreType::Generic {
                name: String::from("TerminalChord"),
                type_args: Vec::new(),
            })
        }
        "string_to_int8" => Some(CoreType::Int8),
        "string_to_int16" => Some(CoreType::Int16),
        "string_to_int32" => Some(CoreType::Int32),
        "string_to_int64" => Some(CoreType::Int64),
        "string_to_uint8" => Some(CoreType::UInt8),
        "string_to_uint16" => Some(CoreType::UInt16),
        "string_to_uint32" => Some(CoreType::UInt32),
        "string_to_uint64" => Some(CoreType::UInt64),
        "string_to_float32" => Some(CoreType::Float32),
        "string_to_float64" => Some(CoreType::Float64),
        "bytes_from_hex" | "bytes_slice" | "read_contents_sync" | "read_bytes_at_offset_sync" => {
            Some(CoreType::Generic {
                name: String::from("Bytes"),
                type_args: Vec::new(),
            })
        }
        "frame_clock_new" => Some(CoreType::Generic {
            name: String::from("FrameClock"),
            type_args: Vec::new(),
        }),
        "string_builder_finish"
        | "string_join"
        | "read_text_sync"
        | "read_first_line_sync"
        | "string_trim_whitespace"
        | "string_take_prefix"
        | "string_take_suffix"
        | "string_extract_range"
        | "string_insert_at"
        | "string_delete_range"
        | "string_replace_range"
        | "get_environment_variable"
        | "get_environment_variable_or" => Some(CoreType::String),
        "take_input" => Some(CoreType::String),
        "stdout_writer" => Some(CoreType::Generic {
            name: String::from("StdoutWriter"),
            type_args: Vec::new(),
        }),
        "stdout_terminal" => Some(CoreType::Generic {
            name: String::from("StdoutTerminal"),
            type_args: Vec::new(),
        }),
        "terminal_supports_ansi" => Some(CoreType::Boolean),
        "print_text_sync"
        | "flush_standard_output_sync"
        | "writer_write_sync"
        | "writer_flush_sync"
        | "sleep_ms_sync"
        | "system_wait_set_remove"
        | "system_owned_wait_registration_retarget"
        | "system_owned_wait_registration_remove"
        | "cancellation_request"
        | "process_control_acknowledge_suspend"
        | "process_control_resume_application"
        | "set_current_working_directory_sync"
        | "frame_clock_wait_next_sync"
        | "string_builder_push"
        | "terminal_clear_screen_on_sync"
        | "terminal_move_cursor_on_sync"
        | "terminal_draw_rows_sync"
        | "terminal_clear_screen_sync"
        | "terminal_move_cursor_sync"
        | "write_contents_sync"
        | "write_text_sync"
        | "write_contents_atomic_sync"
        | "write_text_atomic_sync"
        | "append_contents_sync"
        | "append_text_sync"
        | "write_bytes_at_offset_sync"
        | "create_file_sync"
        | "delete_file_sync"
        | "copy_file_sync"
        | "move_path_sync"
        | "create_directory_sync"
        | "create_directory_recursive_sync"
        | "delete_directory_sync"
        | "delete_directory_recursive_sync" => Some(CoreType::Unit),
        "absolute_path_sync"
        | "current_working_directory_sync"
        | "current_executable_path_sync"
        | "current_executable_directory_sync" => Some(CoreType::Generic {
            name: String::from("FilesystemPath"),
            type_args: Vec::new(),
        }),
        "read_lines_sync" => Some(CoreType::Array(alloc::boxed::Box::new(CoreType::String))),
        "terminal_pause_events_length" | "terminal_chord_released_input_length" => {
            Some(CoreType::Int64)
        }
        "terminal_diagnostics_retained_count"
        | "terminal_diagnostics_omitted_count"
        | "terminal_diagnostics_retained_bytes"
        | "terminal_diagnostics_omitted_bytes"
        | "terminal_chord_binding_id_ordinal" => Some(CoreType::UInt64),
        "path_exists_sync"
        | "is_file_sync"
        | "is_file_nofollow_sync"
        | "is_directory_sync"
        | "is_directory_nofollow_sync"
        | "environment_variable_exists" => Some(CoreType::Boolean),
        "read_metadata_sync" | "read_metadata_nofollow_sync" => Some(CoreType::Generic {
            name: String::from("FileMetadata"),
            type_args: Vec::new(),
        }),
        "list_directory_sync" => Some(CoreType::Array(alloc::boxed::Box::new(CoreType::Generic {
            name: String::from("FilesystemPath"),
            type_args: Vec::new(),
        }))),
        _ => None,
    }
}

/// Convert LLVM return type metadata to fallback `CoreType` when possible.
pub(super) fn llvm_return_type_to_core_type(
    return_type: Option<BasicTypeEnum<'_>>,
) -> Option<CoreType> {
    return_type.map(|llvm_type| match llvm_type {
        BasicTypeEnum::IntType(int_type) => match int_type.get_bit_width() {
            1 => CoreType::Boolean,
            8 => CoreType::Int8,
            16 => CoreType::Int16,
            32 => CoreType::Int32,
            _ => CoreType::Int64,
        },
        BasicTypeEnum::FloatType(float_type) => {
            if float_type.get_bit_width() == 32 {
                CoreType::Float32
            } else {
                CoreType::Float64
            }
        }
        BasicTypeEnum::PointerType(_) => CoreType::String,
        BasicTypeEnum::ArrayType(_) => CoreType::Array(alloc::boxed::Box::new(CoreType::Int64)),
        BasicTypeEnum::StructType(_)
        | BasicTypeEnum::VectorType(_)
        | BasicTypeEnum::ScalableVectorType(_) => CoreType::Unit,
    })
}

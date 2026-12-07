/* 
This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. 
If a copy of the MPL was not distributed with this file, 
You can obtain one at https://mozilla.org/MPL/2.0/. 
*/

//! This example showcases how you can use the "AI Server" deployment style for Cranium. 
//! 
//! While we're using Rust for convenience, the AI Server API is entirely a native dynamic library 
//! (i.e. a DLL on Windows, an SO for Linux, etc.). You should be able to use it with any language 
//! or runtime - as long as you can call arbitrary DLLs (or equivalents) from it.
//! 
//! As a quick recap - "AI Server" means that you run a separate dedicated Bevy app for Cranium. 
//! 
//! This app is entirely self-contained and isolated; it is purely a sandbox for the Cranium AI engine. 
//! This means it has no access to or knowledge of the context that you're using it in - unless you provide it! 
//! 
//! All it does is sit around, wait for AI decision requests, and when one comes - use the world-state you've 
//! updated it with most recently to calculate the best course of action.
//! 
//! I'm not selling it very well, huh?
//! 
//! Except all this also means you can run Cranium does not *require* access to your app's guts! 
//! 
//! As long as you have a way of updating Cranium about the relevant bits of state of your application 
//! via the exposed `cranium_api` methods, you can integrate Cranium's AI engine *anywhere*. 
//! 
//! A Python roguelike? A game in a Lua-based engine? A C++ desktop app? A custom Rust game engine? Embedded? 
//! 
//! Anything goes (as long as you can talk to the API in your environment)!

// We'll use a thread to run Cranium in the background.
use std::{thread};
use std::{time::Duration};

// We'll reuse the types from the Rust library to avoid redeclaring; the example already needed to build 
// cranium_api because of how Cargo examples work, but in a real example we don't quite need this.
use cranium_ffi::{ApiOutMsg, ApiStatus, FFIOption, RequestKey};


// Bindings to the relevant functions in the DLL.
// Note that we are NOT actually calling cranium_api's 'native' Rust methods here, we're calling the DLL!
#[cfg_attr(target_os = "windows", link(name = "target/debug/deps/cranium_api.dll", kind = "dylib"))]
#[cfg_attr(target_os = "linux", link(name = "cranium_api", kind = "dylib"))]
#[cfg_attr(target_os = "android", link(name = "cranium_api", kind = "dylib"))]
#[cfg_attr(target_os = "macos", link(name = "target/debug/deps/cranium_api.dylib", kind = "dylib"))]
// Declares the whole C surface; this demo only exercises part of it.
#[allow(dead_code)]
unsafe extern "C" {
    safe fn cranium_api_version() -> u32;
    safe fn cranium_context_formats_supported() -> u32;
    safe fn cranium_write_context_ffi_preferences(format: u16, mode: u16) -> ApiStatus;
    safe fn cranium_blob_release(blob_id: u64) -> bool;
    safe fn cranium_blob_live_count() -> u64;
    safe fn cranium_create_and_autorun();
    safe fn cranium_shutdown() -> ApiStatus;
    safe fn cranium_keepalive();
    safe fn cranium_await_message() -> FFIOption<ApiOutMsg>;
    safe fn cranium_try_get_message_with_default_timeout() -> FFIOption<ApiOutMsg>;
    safe fn cranium_try_get_message_with_timeout(timeout_milliseconds: u32) -> FFIOption<ApiOutMsg>;
    safe fn cranium_write_ping() -> ApiStatus;
    safe fn cranium_request_spawn_u64(host_id: u64, components: *const core::ffi::c_char, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_spawn_u32(host_id: u32, components: *const core::ffi::c_char, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_spawn_i64(host_id: i64, components: *const core::ffi::c_char, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_spawn_i32(host_id: i32, components: *const core::ffi::c_char, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_spawn_batch_u64(items: *const cranium_ffi::FFISpawnRequest<u64>, count: usize, request_key: RequestKey, out_queued: *mut u64) -> ApiStatus;
    safe fn cranium_request_spawn_batch_u32(items: *const cranium_ffi::FFISpawnRequest<u32>, count: usize, request_key: RequestKey, out_queued: *mut u64) -> ApiStatus;
    safe fn cranium_request_spawn_batch_i64(items: *const cranium_ffi::FFISpawnRequest<i64>, count: usize, request_key: RequestKey, out_queued: *mut u64) -> ApiStatus;
    safe fn cranium_request_spawn_batch_i32(items: *const cranium_ffi::FFISpawnRequest<i32>, count: usize, request_key: RequestKey, out_queued: *mut u64) -> ApiStatus;
    safe fn cranium_request_despawn_u64(host_id: u64, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_despawn_u32(host_id: u32, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_despawn_i64(host_id: i64, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_despawn_i32(host_id: i32, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_despawn_batch_u64(items: *const u64, count: usize, request_key: RequestKey, out_queued: *mut u64) -> ApiStatus;
    safe fn cranium_request_despawn_batch_u32(items: *const u32, count: usize, request_key: RequestKey, out_queued: *mut u64) -> ApiStatus;
    safe fn cranium_request_despawn_batch_i64(items: *const i64, count: usize, request_key: RequestKey, out_queued: *mut u64) -> ApiStatus;
    safe fn cranium_request_despawn_batch_i32(items: *const i32, count: usize, request_key: RequestKey, out_queued: *mut u64) -> ApiStatus;
    safe fn cranium_request_decision_u64(host_id: u64, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_decision_u32(host_id: u32, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_decision_i64(host_id: i64, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_decision_i32(host_id: i32, request_key: RequestKey) -> ApiStatus;
    safe fn cranium_request_decision_batch_u64(items: *const cranium_ffi::FFIDecisionRequest<u64>, count: usize, out_queued: *mut u64) -> ApiStatus;
}

/// A trivial Rusty wrapper for the extern function to make thread::spawn happy.
fn create_and_autorun() {
    cranium_create_and_autorun();
}

/// Reads out whatever came back, and — crucially — releases the context payload.
/// 
/// The payload is Cranium's memory, not ours. Reading it is the only thing we may do with it, and
/// `cranium_blob_release` is the single obligation that comes with that. Forgetting it does not crash
/// anything: the payload is swept about a minute later. It just wastes that minute's worth of RAM.
/// 
/// `host_context` is a borrowed view, not an owned value: `ptr`/`len` point into Cranium's store and
/// are only valid until the release call below. `is_none()` means there is no payload — either we
/// asked for `ContextFfiMode::None`, or encoding failed. The decision itself is still valid.
fn handle_message(msg: &ApiOutMsg) {
    let ApiOutMsg::ActionChosen { 
        host_agent_id, 
        host_action_id, 
        host_context, 
        request_key 
    } = msg else {
        println!("Received a message: {}", msg);
        return;
    };

    println!(
        "ActionChosen - agent: {:?}, action: {:?}, request_key: {:?}",
        host_agent_id, host_action_id, request_key,
    );

    if host_context.is_none() {
        println!("  (no context payload attached)");
        return;
    }

    // SAFETY: `ptr`/`len` describe a live buffer owned by Cranium, released a few lines below and
    // not invalidated in between.
    let bytes = unsafe { core::slice::from_raw_parts(host_context.ptr, host_context.len as usize) };

    match host_context.format {
        // JSON is the only one this example can print; see the negotiation at startup.
        0 => println!("  context (JSON): {}", String::from_utf8_lossy(bytes)),
        other => println!("  context (format tag {}): {} bytes", other, bytes.len()),
    }

    // The whole obligation, in one call.
    cranium_blob_release(host_context.id);
}

/// Creates a Cranium server in the background on a worker thread.
fn spawn_cranium_server() -> thread::JoinHandle<()> {
    thread::spawn(create_and_autorun)
}

/// The main showcase. 
/// 
/// We won't be doing anything serious here as this example is mainly meant to showcase the setup required. 
/// We'll create a Cranium AI Server and do a bit of back-and-forth communication with it, then we'll let 
/// it gracefully shut down using its heartbeat-timeout functionality.
/// 
/// We'll expect the whole thing to run for 3 minutes (assuming the CRANIUM_AUTORUN_HEARTBEAT_TIMEOUT_SECONDS
/// envvar has not been set to a custom value) - we'll send a keepalive at 1 min mark and expect the default 
/// timeout of 2 mins after that point.
fn main() {
    let start_time = std::time::Instant::now();
    println!("Starting server at {:?}", start_time);

    // --- Capability check ---
    //
    // None of this is required to use Cranium, but a host that skips it finds out about a mismatch
    // later, in a far less pleasant way: these are the two things that differ silently between
    // builds, so they are the two things worth asking about out loud.
    let api_version = cranium_api_version();
    if api_version != cranium_ffi::CRANIUM_API_VERSION {
        println!(
            "WARNING: ABI mismatch - bindings expect version {}, library reports {}.",
            cranium_ffi::CRANIUM_API_VERSION, api_version,
        );
    } else {
        println!("Cranium ABI version {}.", api_version);
    }

    let supported = cranium_context_formats_supported();
    println!("Context formats compiled into this build: mask {:#05b}", supported);

    let cranium_thread = spawn_cranium_server();
    let mut ctr = 0u8;
    let mut got_start = false;
    
    while !cranium_thread.is_finished() && !got_start {
        let maybe_msg: Option<ApiOutMsg> = cranium_await_message().into();

        if let Some(msg) = maybe_msg {
            got_start = matches!(msg, ApiOutMsg::CraniumStarted);
            handle_message(&msg);
        }
    }

    // --- Negotiate how contexts come back ---
    //
    // We ask for JSON because this example prints what it receives. Asking for CBOR would work
    // identically; we just could not show you the bytes. Cranium replies with what it will actually
    // send, which may not be what we asked for if this build lacks that backend.
    let requested = cranium_ffi::ContextFormat::Json.tag();
    let requested_mode = cranium_ffi::ContextFfiMode::Full.tag();

    println!("Declaring context FFI preferences: JSON / Full...");

    let negotiated = cranium_write_context_ffi_preferences(requested, requested_mode);
    if !negotiated.is_ok() {
        println!("  failed to send preferences - {:?} (is the server still starting?)", negotiated);
    }

    while !cranium_thread.is_finished() {
        thread::sleep(Duration::from_secs(5));
        println!("Slept for 5s, now at {:?}", start_time.elapsed());
        let pinged = cranium_write_ping();
        match pinged {
            ApiStatus::Ok => println!("Sent a ping"),
            other => println!("Could not ping the server - {:?}", other),
        }

        let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
        if let Some(msg) = maybe_msg {
            handle_message(&msg);
        }

        ctr += 1;

        if ctr == 1 {
            println!("Sending a valid spawn batch RequestKey=1 IDs=[4, 5] (u64) request...");

            let payload_one = unsafe { 
                // NOTE: This is only Unsafe because we have to ensure the nul-terminator is here.
                cranium_ffi::ffi_raw_string_from_str_unchecked(
                    "{
                        \"IntPosition2d\": {\"x\": 51, \"y\": -15},
                        \"AIController\": {}
                    }\0"
                ) 
            };

            let payload_two = unsafe { 
                // NOTE: This is only Unsafe because we have to ensure the nul-terminator is here.
                cranium_ffi::ffi_raw_string_from_str_unchecked(
                    "{
                        \"IntPosition2d\": {\"x\": 15, \"y\": -51},
                        \"AIController\": {}
                    }\0"
                ) 
            };

            // A batch is borrowed, not handed over: Cranium reads these during the call and never
            // frees them, so this array stays ours and goes out of scope normally.
            let batch = [
                cranium_ffi::FFISpawnRequest {
                    host_id: 4,
                    components: payload_one,
                },
                cranium_ffi::FFISpawnRequest {
                    host_id: 5,
                    components: payload_two,
                }
            ];

            let batchsize = batch.len();
            let mut queued = 0u64;

            let status = cranium_request_spawn_batch_u64(batch.as_ptr(), batch.len(), 1, &mut queued);

            println!("Spawn batch status: {:?}, queued: {}", status, queued);
            
            // We send multiple requests batched, so we'll await for confirmation from the whole lot.
            for _ in 0..batchsize {
                let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
                if let Some(msg) = maybe_msg {
                    handle_message(&msg);
                }
            }

            // Decisions batch the same way, except each target carries its own request key - the
            // replies come back individually, and that key is what tells them apart.
            println!("Sending a decision batch for IDs=[4, 5] (u64) request...");

            let decisions = [
                cranium_ffi::FFIDecisionRequest { host_id: 4u64, request_key: 100 },
                cranium_ffi::FFIDecisionRequest { host_id: 5u64, request_key: 101 },
            ];

            let mut queued = 0u64;

            let status = cranium_request_decision_batch_u64(
                decisions.as_ptr(),
                decisions.len(),
                &mut queued,
            );

            println!("Decision batch status: {:?}, queued: {}", status, queued);

            for _ in 0..decisions.len() {
                let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
                if let Some(msg) = maybe_msg {
                    handle_message(&msg);
                }
            }
        }

        if ctr == 2 {
            // Uses an unregistered Component - expected failure. 
            // The point is to illustrate how you'll get errors back from Cranium. 
            println!("Sending an invalid spawn RequestKey=2 ID=6 (u32) request...");
            
            let payload = unsafe { 
                // NOTE: This is only Unsafe because we have to ensure the nul-terminator is here.
                cranium_ffi::ffi_raw_string_from_str_unchecked(
                    "{
                        \"MadeUpComponent\": {\"val\": 66},
                        \"AIController\": {}
                    }\0"
                ) 
            };

            cranium_request_spawn_u32(6, payload, 2);
            
            let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_timeout(1000).into();
            if let Some(msg) = maybe_msg {
                handle_message(&msg);
            }
        }

        if ctr == 3 {
            // Because the previous request (key=2) failed, this will fail too.
            // The point is to illustrate how you'll get errors back from Cranium. 
            println!("Sending an invalid despawn, RequestKey=3 ID=6 (u32) request...");

            cranium_request_despawn_u32(6, 3);
            
            let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
            if let Some(msg) = maybe_msg {
                handle_message(&msg);
            }
        }

        if ctr == 4 {
            println!("Sending a RequestKey=4 ID=5 (u64), AI Decision request...");
            cranium_request_decision_u64(5, 4u64);

            // We absolutely can send multiple requests in one tick too:
            println!("Sending a valid spawn RequestKey=9001 ID=-1009 (i32) request...");
            cranium_request_spawn_i32(
                -1009, 
                unsafe { 
                    // SAFETY: The nul-terminator is right there (the '\0')
                    cranium_ffi::ffi_raw_string_from_str_unchecked(
                    "{
                        \"IntPosition2d\": {\"x\": 15, \"y\": -51},
                        \"AIController\": {}
                    }\0"
                ) }, 
                9001
            );

            println!("Sending a valid spawn RequestKey=1009 ID=-9001 (i64) request...");
            cranium_request_spawn_i64(
                -9001, 
                unsafe {
                    // SAFETY: The nul-terminator is right there (the '\0')
                    cranium_ffi::ffi_raw_string_from_str_unchecked(
                        "{
                            \"IntPosition2d\": {\"x\": 15, \"y\": -51},
                            \"AIController\": {}
                        }\0"
                    )
                },
                1009
            );
            
            // We've sent multiple requests, so we'll await multiple responses.
            // 
            // The responses may arrive out-of-order depending on when the underlying Systems run. 
            // So, do NOT rely on the order of sends and receives - that's what Request Keys are for. 
            // E.g. a Response carrying a Request Key=1 is addressing a Request with Request Key=1.
            let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
            if let Some(msg) = maybe_msg {
                handle_message(&msg);
            }
            
            let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
            if let Some(msg) = maybe_msg {
                handle_message(&msg);
            }
            
            let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
            if let Some(msg) = maybe_msg {
                handle_message(&msg);
            }
        }

        if ctr == 5 {
            println!("Sending a despawn, RequestKey=555 ID=5 (u64) request...");

            cranium_request_despawn_u64(5, 555);
            
            let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
            if let Some(msg) = maybe_msg {
                handle_message(&msg);
            }
        }

        if ctr == 6 {
            println!("Sending a RequestKey=1337 ID=9001 (u32), AI Decision request...");
            cranium_request_decision_u32(9001u32, 1337);
            
            println!("Sending a RequestKey=7332 ID=-1009 (i32), AI Decision request...");
            cranium_request_decision_i32(-1009, 7332);
            
            println!("Sending a RequestKey=2337 ID=-9001 (i64), AI Decision request...");
            cranium_request_decision_i64(-9001, 2337);
            
            let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
            if let Some(msg) = maybe_msg {
                handle_message(&msg);
            }
            
            let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
            if let Some(msg) = maybe_msg {
                handle_message(&msg);
            }

            // Everything we were handed above should have been released by now, which is what this
            // counter is for: it is the cheap answer to "did I leak a payload?".
            println!("Payloads still held by Cranium: {}", cranium_blob_live_count());
        }

        if ctr == 7 {
            println!("Sending a Despawn RequestKey=70707 ID=-1009 (i32), AI Decision request...");
            cranium_request_despawn_i32(-1009, 70707);
            
            println!("Sending a Despawn RequestKey=80808 ID=-9001 (i64), AI Decision request...");
            cranium_request_despawn_i64(-9001, 80808);
            
            let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
            if let Some(msg) = maybe_msg {
                handle_message(&msg);
            }
            
            let maybe_msg: Option<ApiOutMsg> = cranium_try_get_message_with_default_timeout().into();
            if let Some(msg) = maybe_msg {
                handle_message(&msg);
            }
        }

        if ctr == 12 || ctr == 24 {
            println!("Sending a keep-alive heartbeat...");
            cranium_keepalive();
        }

        if ctr == 64 {
            // We should not reach this normally, as the timeout should kill the app.
            // For illustration though, this is how you tear down the server via FFI.
            println!("Shutting down Cranium...");

            // No blob cleanup needed here: stopping the server reclaims whatever the host still holds
            // and logs how many, so a leak is reported rather than silently inherited.
            cranium_shutdown();
        }
    }
}

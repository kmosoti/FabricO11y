#![deny(unsafe_op_in_unsafe_fn)]
use fabric_app_core::{Event, MAX_RESPONSE_BYTES, State};
use fabric_query_contract::QueryRequest;
use serde::Deserialize;
use std::sync::Mutex;

// Single browser instance, one synchronous transition at a time. JS fills the
// reserved input memory before calling transition; no Rust references escape.
const INPUT_LIMIT: usize = MAX_RESPONSE_BYTES * 6 + 4096;
static INPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static OUTPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static STATE: Mutex<Option<State>> = Mutex::new(None);

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Command {
    Start {
        request: Box<QueryRequest>,
        expected_authority: String,
    },
    Next,
    Select {
        index: usize,
    },
    Response {
        generation: u32,
        bytes: String,
    },
    Cancel,
    Disconnected,
}
#[unsafe(no_mangle)]
pub extern "C" fn input_ptr(len: usize) -> *mut u8 {
    if len > INPUT_LIMIT {
        return std::ptr::null_mut();
    }
    let mut input = INPUT.lock().unwrap();
    input.resize(len, 0);
    input.as_mut_ptr()
}
#[unsafe(no_mangle)]
pub extern "C" fn transition() {
    let input = INPUT.lock().unwrap();
    let mut state = STATE.lock().unwrap();
    let state = state.get_or_insert_with(State::default);
    let result = serde_json::from_slice::<Command>(&input)
        .map_err(|_| "Invalid command".to_owned())
        .and_then(|cmd| {
            let event = match cmd {
                Command::Start {
                    request,
                    expected_authority,
                } => Event::Start {
                    request,
                    expected_authority,
                },
                Command::Next => Event::Next,
                Command::Select { index } => Event::Select(index),
                Command::Response { generation, bytes } => Event::Response {
                    generation,
                    bytes: bytes.into_bytes(),
                },
                Command::Cancel => Event::Cancel,
                Command::Disconnected => Event::Disconnected,
            };
            state.transition(event).map_err(|e| format!("{e:?}"))
        });
    let result = match result {
        Ok(t) => serde_json::json!({"state": state, "transition": t}),
        Err(e) => serde_json::json!({"state": state, "error": e}),
    };
    *OUTPUT.lock().unwrap() = serde_json::to_vec(&result).unwrap();
}
#[unsafe(no_mangle)]
pub extern "C" fn output_ptr() -> *const u8 {
    OUTPUT.lock().unwrap().as_ptr()
}
#[unsafe(no_mangle)]
pub extern "C" fn output_len() -> usize {
    OUTPUT.lock().unwrap().len()
}

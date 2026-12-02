//! Android JNI bridge aligned 1:1 with `com.w2w.app.protocol.W2wNative` (`@JvmStatic` methods).
//!
//! Enabled via `--features android-jni` when building `libw2w_core.so` for Android targets.

use jni::objects::{JClass, JString};
use jni::sys::jstring;
use jni::JNIEnv;
use w2w_proto::{compute_sas_code, decode_signal, encode_signal, CompactSignal, NetworkProfile};

use crate::diagnostics::diagnose_connection;

fn return_jstring(env: &mut JNIEnv<'_>, s: &str) -> jstring {
    match env.new_string(s) {
        Ok(js) => js.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

fn error_json(msg: &str) -> String {
    serde_json::json!({ "error": msg }).to_string()
}

fn read_jstring(env: &mut JNIEnv<'_>, s: &JString<'_>) -> Result<String, String> {
    if s.is_null() {
        return Err("null JNI string".into());
    }
    env.get_string(s)
        .map(|js| js.into())
        .map_err(|e| format!("invalid JNI string: {e}"))
}

/// `@JvmStatic private external fun nativeCoreVersion(): String`
#[no_mangle]
pub extern "system" fn Java_com_w2w_app_protocol_W2wNative_nativeCoreVersion(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
) -> jstring {
    return_jstring(&mut env, env!("CARGO_PKG_VERSION"))
}

/// `@JvmStatic private external fun nativeComputeSas(nonceA: String, nonceB: String): String`
#[no_mangle]
pub extern "system" fn Java_com_w2w_app_protocol_W2wNative_nativeComputeSas(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    nonce_a: JString<'_>,
    nonce_b: JString<'_>,
) -> jstring {
    let out = (|| -> Result<String, String> {
        let a = read_jstring(&mut env, &nonce_a)?;
        let b = read_jstring(&mut env, &nonce_b)?;
        Ok(compute_sas_code(&a, &b))
    })();

    match out {
        Ok(sas) => return_jstring(&mut env, &sas),
        Err(err) => return_jstring(&mut env, &error_json(&err)),
    }
}

/// `@JvmStatic private external fun nativeEncodeOfflineCode(signalJson: String): String`
///
/// Accepts a JSON-serialized `CompactSignal` and returns `w2w1:...` (or `{"error":"..."}`).
#[no_mangle]
pub extern "system" fn Java_com_w2w_app_protocol_W2wNative_nativeEncodeOfflineCode(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    signal_json: JString<'_>,
) -> jstring {
    let out = (|| -> Result<String, String> {
        let json = read_jstring(&mut env, &signal_json)?;
        let sig: CompactSignal =
            serde_json::from_str(&json).map_err(|e| format!("invalid signal JSON: {e}"))?;
        encode_signal(&sig).map_err(|e| e.to_string())
    })();

    match out {
        Ok(code) => return_jstring(&mut env, &code),
        Err(err) => return_jstring(&mut env, &error_json(&err)),
    }
}

/// `@JvmStatic private external fun nativeDecodeOfflineCode(code: String): String`
///
/// Accepts a `w2w1:...` code and returns JSON-serialized `CompactSignal` (or `{"error":"..."}`).
#[no_mangle]
pub extern "system" fn Java_com_w2w_app_protocol_W2wNative_nativeDecodeOfflineCode(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    code: JString<'_>,
) -> jstring {
    let out = (|| -> Result<String, String> {
        let raw = read_jstring(&mut env, &code)?;
        let sig = decode_signal(&raw).map_err(|e| e.to_string())?;
        serde_json::to_string(&sig).map_err(|e| e.to_string())
    })();

    match out {
        Ok(json) => return_jstring(&mut env, &json),
        Err(err) => return_jstring(&mut env, &error_json(&err)),
    }
}

/// `@JvmStatic private external fun nativeDiagnoseNetwork(localProfileJson: String, remoteProfileJson: String, failureHint: String): String`
#[no_mangle]
pub extern "system" fn Java_com_w2w_app_protocol_W2wNative_nativeDiagnoseNetwork(
    mut env: JNIEnv<'_>,
    _class: JClass<'_>,
    local_profile_json: JString<'_>,
    remote_profile_json: JString<'_>,
    failure_hint: JString<'_>,
) -> jstring {
    let out = (|| -> Result<String, String> {
        let local_str = read_jstring(&mut env, &local_profile_json)?;
        let remote_str = read_jstring(&mut env, &remote_profile_json)?;
        let hint_str = if failure_hint.is_null() {
            String::new()
        } else {
            read_jstring(&mut env, &failure_hint)?
        };
        let local: NetworkProfile = serde_json::from_str(&local_str)
            .map_err(|e| format!("invalid local NetworkProfile JSON: {e}"))?;
        let remote: NetworkProfile = serde_json::from_str(&remote_str)
            .map_err(|e| format!("invalid remote NetworkProfile JSON: {e}"))?;
        let hint = if hint_str.trim().is_empty() {
            None
        } else {
            Some(hint_str.as_str())
        };
        let diag = diagnose_connection(&local, &remote, hint);
        serde_json::to_string(&diag).map_err(|e| e.to_string())
    })();

    match out {
        Ok(json) => return_jstring(&mut env, &json),
        Err(err) => return_jstring(&mut env, &error_json(&err)),
    }
}

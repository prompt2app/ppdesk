//! PP远程移动端的 Rust 桥：把 ppdesk-core（信令、会话管理）和 ppdesk-viewer（WebRTC、解码）接给 Flutter。
//! 第一版只做控制端：画面由 openh264 软解，转 RGBA 后交给 Dart 显示。

pub mod api;
mod frb_generated;
mod bus;
mod h264;
mod native;
mod presenter;
mod vault;

#[cfg(target_os = "android")]
#[jni::jni_mangle("dev.prompt2app.ppdesk_mobile.MainActivity")]
pub fn initTls<'local>(
    mut env: jni::EnvUnowned<'local>,
    _activity: jni::objects::JObject<'local>,
    context: jni::objects::JObject<'local>,
) {
    env.with_env(|env| rustls_platform_verifier::android::init_with_env(env, context))
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>();
}

/// 「记住密码」的主密钥（MasterKey.kt）
#[cfg(target_os = "android")]
#[jni::jni_mangle("dev.prompt2app.ppdesk_mobile.MainActivity")]
pub fn initVault<'local>(mut env: jni::EnvUnowned<'local>, _activity: jni::objects::JObject<'local>, key: jni::objects::JByteArray<'local>) {
    env.with_env(|env| -> Result<(), jni::errors::Error> {
        vault::set_master_key(&env.convert_byte_array(&key)?);
        Ok(())
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>();
}

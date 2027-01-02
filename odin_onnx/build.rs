/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

// on macOS the prebuilt ONNX runtime objects (ort-sys) reference `___isPlatformVersionAtLeast` (availability checks),
// which is provided by clang's compiler runtime. Rust links with `-nodefaultlibs`, i.e. without it, which fails for
// release builds (fat LTO). Link it explicitly (the clang runtime dir comes from the C compiler that is used for linking)
fn main () {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let cc = std::env::var("CC").unwrap_or_else( |_| "cc".to_string());
        match std::process::Command::new( &cc).arg("--print-runtime-dir").output() {
            Ok(out) if out.status.success() => {
                let dir = String::from_utf8_lossy( &out.stdout).trim().to_string();
                if std::path::Path::new( &dir).join("libclang_rt.osx.a").is_file() {
                    println!("cargo:rustc-link-search=native={dir}");
                    println!("cargo:rustc-link-lib=static=clang_rt.osx");
                } else {
                    println!("cargo:warning=no libclang_rt.osx.a in {dir} - release builds might fail to link ONNX runtime");
                }
            }
            _ => println!("cargo:warning=cannot get runtime dir of {cc} - release builds might fail to link ONNX runtime")
        }
    }
}

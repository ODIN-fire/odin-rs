/*
 * Copyright © 2024, United States Government, as represented by the Administrator of
 * the National Aeronautics and Space Administration. All rights reserved.
 *
 * The “ODIN” software is licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License. You may obtain a copy
 * of the License at http://www.apache.org/licenses/LICENSE-2.0.
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */
use std::{ffi::CStr, str::Utf8Error, path::Path};
use std::ptr::null;
use thiserror::Error;
use crate::pc_char_to_string;
use gdal::errors::GdalError;
use gdal_sys::{CPLErr::CE_None, CPLErr};

pub type Result<T> = std::result::Result<T, OdinGdalError>;

#[derive(Error,Debug)]
pub enum OdinGdalError {
    #[error("invalid file name {0}")]
    InvalidFileName(String),

    #[error("GDAL function {0} failed")]
    GdalFunctionFailed(&'static str),

    #[error("no spatial reference system")]
    NoSpatialReferenceSystem,

    #[error("failed to convert to C string {0}")]
    CStringConversion( #[from] std::ffi::NulError),

    #[error("IO error {0}")]
    IOError( #[from] std::io::Error),

    #[error("UTF-8 error {0}")]
    Utf8Error( #[from] std::str::Utf8Error),

    #[error("String to float conversion error {0}")]
    FloatConversionError( #[from] std::num::ParseFloatError),

    #[error("OdinNetError {0}")]
    OdinNetError( #[from] odin_common::net::OdinNetError),

    #[error("OdinBuildError {0}")]
    OdinBuildError( #[from] odin_build::OdinBuildError),

    #[error("OdinImageError {0}")]
    OdinImageError( #[from] odin_image::OdinImageError),

    /// errors reported by the GDAL backend (as text, so that the backend type is not part of the API)
    #[error("gdal error {0}")]
    Gdal(String),

    #[error("gdal error {0}")]
    MiscError(String),

    #[error("last gdal error {0}")]
    LastGdalError(String)
}

impl From<gdal::errors::GdalError> for OdinGdalError {
    fn from (e: gdal::errors::GdalError)->Self { OdinGdalError::Gdal( e.to_string()) }
}

pub fn reset_last_gdal_error() {
    unsafe {
        gdal_sys::CPLErrorReset();
    }
}

pub fn last_gdal_err_description() -> Option<String> {
    unsafe {
        let err = gdal_sys::CPLGetLastErrorType();
        if err != gdal_sys::CPLErr::CE_None {
            let err_no = gdal_sys::CPLGetLastErrorNo();
            let p_msg = gdal_sys::CPLGetLastErrorMsg();

            gdal_sys::CPLErrorReset();

            if p_msg != null() {
                let msg_cstr = CStr::from_ptr(p_msg);
                Some(format!("{}:{}: {}", err, err_no, msg_cstr.to_string_lossy()))
            } else {
                Some(format!("{}:{}", err, err_no))
            }
        } else {
            None
        }
    }
}

pub(crate) fn gdal_error(e: GdalError) -> OdinGdalError {
    OdinGdalError::from(e)
}

pub(crate) fn map_gdal_error <T> (res: std::result::Result<T,GdalError>) -> Result<T> {
    res.map_err( OdinGdalError::from)
}

pub fn last_gdal_error() -> OdinGdalError {
    OdinGdalError::LastGdalError(last_gdal_err_description().unwrap_or_else(|| "none".to_string()))
}

pub(crate) fn last_cpl_err(cpl_err_class: CPLErr::Type) -> GdalError {
    let last_err_no = unsafe { gdal_sys::CPLGetLastErrorNo() };
    let last_err_msg = pc_char_to_string(unsafe { gdal_sys::CPLGetLastErrorMsg() });
    unsafe { gdal_sys::CPLErrorReset() };
    GdalError::CplError {
        class: cpl_err_class,
        number: last_err_no,
        msg: last_err_msg,
    }
}

pub fn misc_error(s: String) -> OdinGdalError {
    OdinGdalError::MiscError(s)
}

pub fn invalid_filename(p: impl AsRef<Path>) -> OdinGdalError {
    let fname: String = p.as_ref().file_name().map( |fname| fname.to_string_lossy().to_string()).unwrap_or("<unknown>".to_string());
    OdinGdalError::InvalidFileName( fname)
}

macro_rules! op_failed {
    ($fmt:literal $(, $arg:expr )* ) => {
        OdinGdalError::MiscError( format!( $fmt $(, $arg)* ))
    };
}
pub (crate) use op_failed;

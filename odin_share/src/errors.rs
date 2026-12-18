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

 use thiserror::Error;
 use serde_json;

 pub type Result<T> = std::result::Result<T, OdinShareError>;
 pub type OdinShareResult<T> = std::result::Result<T, OdinShareError>;
 
 #[derive(Error,Debug)]
 pub enum OdinShareError {
    #[error("I/O error {0}")]
    IOError( #[from] std::io::Error),

    #[error("JSON error {0}")]
    JsonError( #[from] serde_json::Error),

    #[error("actor error {0}")]
    ActorError( #[from] odin_actor::errors::OdinActorError),

    #[error("database error {0}")]
    Db( String ),

    #[error("invalid key: {0}")]
    InvalidKey( String ),

    #[error("invalid value: {0}")]
    InvalidValue( String ),

    #[error("key exists: {0}")]
    KeyExists( String ),

    #[error("not found: {0}")]
    NotFound( String ),

    // generic error
    #[error("operation failed: {0}")]
    OpFailed( String ),
}

pub fn op_failed (msg: impl ToString)->OdinShareError {
    OdinShareError::OpFailed(msg.to_string())
}
impl From<rusqlite::Error> for OdinShareError {
    fn from (e: rusqlite::Error)->Self { OdinShareError::Db( e.to_string()) }
}

impl From<tokio_rusqlite::Error<OdinShareError>> for OdinShareError {
    fn from (e: tokio_rusqlite::Error<OdinShareError>)->Self {
        match e {
            tokio_rusqlite::Error::Error(e) => e,
            e => OdinShareError::Db( e.to_string())
        }
    }
}

impl From<tokio_rusqlite::Error<rusqlite::Error>> for OdinShareError {
    fn from (e: tokio_rusqlite::Error<rusqlite::Error>)->Self { OdinShareError::Db( e.to_string()) }
}

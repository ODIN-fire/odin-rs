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

//! stand-alone testbed for UI components that are shown on top of a virtual globe and interact with it, e.g. the
//! interactive geo entry functions and editors of odin_cesium.js / editor.js, spotlight windows (image, attribute and
//! snapshot windows) and modal dialogs. This is `basic_globe` with an additional "Globe UI Test" window
//! (see `assets/test_cesium_ui.js`). Analogous to `odin_server/src/bin/test_ui.rs`, which does not include a globe

use odin_actor::prelude::*;
use odin_server::{code_service::CodeService, prelude::*};
use odin_cesium::{load_asset, ImgLayerService};

pub struct TestCesiumUiService {}

impl SpaService for TestCesiumUiService {

    fn add_dependencies (&self, spa_builder: SpaServiceList) -> SpaServiceList {
        spa_builder
            .add( build_service!( => ImgLayerService::new())) // this automatically includes Cesium and UI services
            .add( build_service!( => CodeService::new())) // for attribute inputs with syntax highlighting
    }

    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>  {
        spa.add_assets( self_crate!(), load_asset);
        spa.add_module( asset_uri!("test_cesium_ui.js"));
        Ok(())
    }
}

run_actor_system!( actor_system => {
    let _hserver = spawn_actor!( actor_system, "server",
        SpaServer::new(
            odin_server::load_config("spa_server.ron")?,
            "test_cesium_ui",
            SpaServiceList::new()
                .add( build_service!( => TestCesiumUiService{} ))
        )
    )?;
    Ok(())
});

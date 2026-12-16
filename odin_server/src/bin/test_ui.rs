use odin_server::{code_service::CodeService, prelude::*, add_get_paths_route};
use odin_actor::prelude::*;
use async_trait::async_trait;

/// max number of directory levels sent to clients for `ui_dialogs.savePath(..)` choices
const MAX_PATH_DEPTH: usize = 3;

pub struct TestUiService {}

#[async_trait]
impl SpaService for TestUiService {

    fn add_dependencies (&self, spa_builder: SpaServiceList) -> SpaServiceList {
        spa_builder
            .add( build_service!( => UiService::new()))
            .add( build_service!( => CodeService::new()))
    }

    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>  {
        spa.add_module( asset_uri!("test_ui.js"));

        // GetPaths: subdirectory choices for savePath dialogs. Clients only see the logical root name "data"
        add_get_paths_route( spa, Self::mod_path(), vec![ ("data".to_string(), odin_build::data_dir().clone()) ], MAX_PATH_DEPTH);

        Ok(())
    }
}

run_actor_system!( actor_system => {
    let _hserver = spawn_actor!( actor_system, "server",
        SpaServer::new(
            odin_server::load_config("spa_server.ron")?,
            "test_ui",
            SpaServiceList::new()
                .add( build_service!( => TestUiService{} ))
        )
    )?;
    Ok(())
});

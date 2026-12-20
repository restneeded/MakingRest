//! Unreal adapter for Zircon/UE4SS/Dumper-7 JSON or SDK text. The normalized JSON shape
//! is accepted directly; SDK headers are parsed for class/field comments.

use crate::adapters::il2cpp;
use crate::model::EngineModel;
use makingrest_wbcore::WbResult;
use makingrest_wbcore::taxonomy::EngineFamily;

pub fn parse(text: &str) -> WbResult<EngineModel> {
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let mut model = crate::adapters::generic::parse_json(text)?;
        model.engine = EngineFamily::Unreal;
        if model.source == "dump-import@1" {
            model.source = "zircon@0.10.0".into();
        }
        return Ok(model);
    }
    let mut model = il2cpp::parse(text)?;
    model.engine = EngineFamily::Unreal;
    model.source = "ue-sdk-import@1".into();
    Ok(model)
}

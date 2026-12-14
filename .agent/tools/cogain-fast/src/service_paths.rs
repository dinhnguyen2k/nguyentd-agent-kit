//! Phân loại đường dẫn file Service backend mới theo ADR-0006, dùng cho guard R10 trước khi agent tạo file.
//! Luật diff đầy đủ khi commit do `backend/scripts/check-backend-conventions.mjs` của team đảm nhận.
const SERVICES_PREFIX: &str = "backend/src/Services/";
const ALLOWED_PARTIALS: [&str; 5] = ["Method", "Import", "Export", "Excel", "Print"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BackendPathViolation {
    MicroPartialService { suffix: String },
    SeparatePrintService,
}

pub(crate) fn classify_new_service_path(rel_path: &str) -> Option<BackendPathViolation> {
    let path = rel_path.replace('\\', "/");
    if !path.starts_with(SERVICES_PREFIX) || !path.ends_with(".cs") {
        return None;
    }
    let name = path.rsplit('/').next().unwrap_or(&path);

    if path.contains("/Implement/") {
        if let Some(suffix) = name
            .strip_suffix(".cs")
            .and_then(|stem| stem.rsplit_once("Service."))
            .and_then(|(prefix, suffix)| (!prefix.is_empty() && !suffix.is_empty()).then_some(suffix))
        {
            if !ALLOWED_PARTIALS.contains(&suffix) {
                return Some(BackendPathViolation::MicroPartialService { suffix: suffix.to_owned() });
            }
        }
    }

    let in_service_layer = path.contains("/Implement/") || path.contains("/Interface/") || path.contains("/Interfaces/");
    let is_separate_print_service = name
        .strip_suffix("PrintService.cs")
        .map(|prefix| prefix.strip_prefix('I').unwrap_or(prefix))
        .is_some_and(|entity_prefix| !entity_prefix.is_empty());
    (in_service_layer && is_separate_print_service).then_some(BackendPathViolation::SeparatePrintService)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_new_service_path_matches_adr_0006_matrix() {
        for suffix in ALLOWED_PARTIALS {
            let p = format!("backend/src/Services/HR/HR.Services/Implement/DemoService.{suffix}.cs");
            assert_eq!(classify_new_service_path(&p), None, "allowed suffix {suffix}");
        }
        let micro = |suffix: &str| Some(BackendPathViolation::MicroPartialService { suffix: suffix.to_owned() });
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/DemoService.PublicSubmit.cs"), micro("PublicSubmit"));
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/DemoService.Import.Parsing.cs"), micro("Import.Parsing"));
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/FooService.BarService.Extra.cs"), micro("Extra"));
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/FooService.BarService.Method.cs"), None);
        assert_eq!(classify_new_service_path("backend/src/Services/MasterData/MasterData.API/GrpcServices/MasterDataInfoGrpcService.cs"), None);
        assert_eq!(classify_new_service_path("backend/src/Services/MasterData/MasterData.API/GrpcServices/MasterDataInfoGrpcService.Employee.cs"), None);
        let print = Some(BackendPathViolation::SeparatePrintService);
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/DemoPrintService.cs"), print);
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Interfaces/IDemoPrintService.cs"), print);
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/PrintService.cs"), None);
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Interfaces/IPrintService.cs"), None);
    }
}

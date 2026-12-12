use crate::local_commit::{self, StagedPath};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

const ADR_REF: &str = "docs/adr/0006-backend-service-structure-and-validation-boundary.md";
const SERVICES_PREFIX: &str = "backend/src/Services/";
const ALLOWED_PARTIALS: [&str; 5] = ["Method", "Import", "Export", "Excel", "Print"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BackendPathViolation {
    MicroPartialService { suffix: String },
    SeparatePrintService,
}

pub(crate) fn classify_new_service_path(rel_path: &str) -> Option<BackendPathViolation> {
    let path = normalize_path(rel_path);
    if !is_relevant_path(&path) {
        return None;
    }
    let name = basename(&path);

    if path.contains("/Implement/") {
        if let Some(suffix) = name
            .strip_suffix(".cs")
            .and_then(|stem| stem.rsplit_once("Service."))
            .and_then(|(prefix, suffix)| {
                (!prefix.is_empty() && !suffix.is_empty()).then_some(suffix)
            })
        {
            if !ALLOWED_PARTIALS.contains(&suffix) {
                return Some(BackendPathViolation::MicroPartialService {
                    suffix: suffix.to_owned(),
                });
            }
        }
    }

    let in_service_layer = path.contains("/Implement/")
        || path.contains("/Interface/")
        || path.contains("/Interfaces/");
    let is_separate_print_service = name
        .strip_suffix("PrintService.cs")
        .map(|prefix| prefix.strip_prefix('I').unwrap_or(prefix))
        .is_some_and(|entity_prefix| !entity_prefix.is_empty());
    if in_service_layer && is_separate_print_service {
        return Some(BackendPathViolation::SeparatePrintService);
    }

    None
}

struct AddedLine {
    number: usize,
    text: String,
}

fn normalize_path(path: &str) -> String {
    let mut normalized = path.replace('\\', "/");
    while normalized.starts_with("./") {
        normalized.drain(..2);
    }
    let mut result = String::with_capacity(normalized.len());
    let mut previous_slash = false;
    for character in normalized.chars() {
        if character == '/' {
            if !previous_slash {
                result.push(character);
            }
            previous_slash = true;
        } else {
            result.push(character);
            previous_slash = false;
        }
    }
    result
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn is_added_or_renamed(status: &str) -> bool {
    status == "A" || status.starts_with('R')
}

fn is_modified_or_added_or_renamed(status: &str) -> bool {
    status == "A" || status == "M" || status.starts_with('R')
}

fn is_relevant_path(path: &str) -> bool {
    path.starts_with(SERVICES_PREFIX) && path.ends_with(".cs")
}

fn check_path_rules(entries: &[StagedPath]) -> Vec<String> {
    let mut errors = Vec::new();
    for entry in entries {
        let path = normalize_path(&entry.path);
        if !is_added_or_renamed(&entry.status) {
            continue;
        }
        match classify_new_service_path(&path) {
            Some(BackendPathViolation::MicroPartialService { suffix }) => {
                errors.push(format!(
                    "[ERROR] {path}\n  - Phát hiện micro-partial service với hậu tố không hợp lệ \".{suffix}.cs\".\n  - Lý do: Tách nhỏ *Service.*.cs bừa bãi gây phân mảnh ngữ cảnh, khó theo dõi và dễ bỏ sót invariant giữa các luồng.\n  - Cách xử lý: Gom vào <Entity>Service.cs và chia bằng #region, hoặc chỉ dùng 1 trong 5 hậu tố chuẩn (Method, Import, Export, Excel, Print).\n  - Tham chiếu: {ADR_REF}\n"
                ));
            }
            Some(BackendPathViolation::SeparatePrintService) => {
                errors.push(format!(
                    "[ERROR] {path}\n  - Không tách interface/service in riêng lẻ (*PrintService.cs / I*PrintService.cs) chỉ cho 1 method.\n  - Cách xử lý: Đặt Print*Async vào partial class <Entity>Service tại <Entity>Service.Print.cs và khai báo trên I<Entity>Service.\n  - Tham chiếu: {ADR_REF}\n"
                ));
            }
            None => {}
        }
    }
    errors
}

fn parse_added_lines(diff: &str) -> Vec<AddedLine> {
    let mut added = Vec::new();
    let mut current_line = 0usize;
    for raw in diff.lines() {
        if raw.starts_with("@@") {
            if let Some(new_range) = raw.split_once('+').map(|(_, range)| range) {
                let number = new_range
                    .split(|character: char| !character.is_ascii_digit())
                    .next()
                    .unwrap_or_default();
                current_line = number.parse().unwrap_or(0);
            }
            continue;
        }
        if raw.starts_with("+++") || raw.starts_with("---") {
            continue;
        }
        if let Some(text) = raw.strip_prefix('+') {
            added.push(AddedLine {
                number: if current_line == 0 { 1 } else { current_line },
                text: text.to_owned(),
            });
            if current_line > 0 {
                current_line += 1;
            }
        } else if !raw.starts_with('\\') && !raw.starts_with('-') && current_line > 0 {
            current_line += 1;
        }
    }
    added
}

fn has_field_failure_return(text: &str) -> bool {
    static FAILURE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"Result(?:<[^>()]+>)?\.Failure\(\s*"Trường"#).unwrap()
    });
    text.contains("return \"Trường") || FAILURE.is_match(text)
}

fn check_validation_warnings(root: &Path, entries: &[StagedPath]) -> Result<(), String> {
    let mut warnings: BTreeMap<String, (Vec<usize>, Vec<String>)> = BTreeMap::new();
    for entry in entries {
        let path = normalize_path(&entry.path);
        if !is_modified_or_added_or_renamed(&entry.status)
            || !is_relevant_path(&path)
            || !path.contains("/Implement/")
        {
            continue;
        }
        let name = basename(&path);
        if !name.contains("Service") || name.ends_with("Validators.cs") {
            continue;
        }

        let diff = local_commit::git(root, &[
            "--literal-pathspecs", "diff", "--cached", "-U0", "--no-color", "--no-ext-diff",
            "--no-textconv", "--", &entry.path,
        ])?;
        let added = parse_added_lines(&diff);
        let mut lines = Vec::new();
        let mut reasons = Vec::new();
        for item in &added {
            if item.text.contains("Enum.IsDefined(") {
                lines.push(item.number);
                reasons.push("Enum.IsDefined(".to_owned());
            }
            if item.text.contains("ExceedsLength(") {
                lines.push(item.number);
                reasons.push("ExceedsLength(".to_owned());
            }
            for pattern in ["Regex.IsMatch(", ".Length >"] {
                if item.text.contains(pattern)
                    && added.iter().any(|other| {
                        item.number.abs_diff(other.number) <= 3
                            && has_field_failure_return(&other.text)
                    })
                {
                    lines.push(item.number);
                    reasons.push(format!("{pattern} + thông báo lỗi \"Trường...\""));
                }
            }
        }
        lines.sort_unstable();
        lines.dedup();
        reasons.sort();
        reasons.dedup();
        if !lines.is_empty() {
            warnings.insert(path, (lines, reasons));
        }
    }
    if !warnings.is_empty() {
        eprintln!(
            "[check-backend-conventions] CẢNH BÁO (không chặn commit): {} tệp có dấu hiệu stateless DTO validation trong Service.\n",
            warnings.len()
        );
        for (path, (lines, reasons)) in warnings {
            let line_numbers = lines
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            eprintln!("[WARN] {path} (dòng {line_numbers})");
            eprintln!("  - Dấu hiệu phát hiện: {}", reasons.join("; "));
            eprintln!("  - Khuyến nghị: Đưa stateless DTO validation sang AbstractValidator<TDto> tại *Validators.cs; Service chỉ giữ normalize và stateful/DB validation.");
            eprintln!("  - Tham chiếu: {ADR_REF}\n");
        }
    }
    Ok(())
}

pub(crate) fn check(root: &Path, entries: &[StagedPath]) -> Result<bool, String> {
    if std::env::var("SKIP_BACKEND_CONVENTION_CHECK").as_deref() == Ok("1") {
        return Ok(true);
    }
    let relevant = entries
        .iter()
        .any(|entry| is_relevant_path(&normalize_path(&entry.path)));
    if !relevant {
        return Ok(true);
    }

    let errors = check_path_rules(entries);
    check_validation_warnings(root, entries)?;
    if errors.is_empty() {
        Ok(true)
    } else {
        eprintln!(
            "[check-backend-conventions] Chặn commit: phát hiện {} lỗi quy ước backend.\n",
            errors.len()
        );
        for error in errors {
            eprintln!("{error}");
        }
        Ok(false)
    }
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
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/DemoService.PublicSubmit.cs"),
            Some(BackendPathViolation::MicroPartialService { suffix: "PublicSubmit".to_owned() })
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/DemoService.Import.Parsing.cs"),
            Some(BackendPathViolation::MicroPartialService { suffix: "Import.Parsing".to_owned() })
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/FooService.BarService.Extra.cs"),
            Some(BackendPathViolation::MicroPartialService { suffix: "Extra".to_owned() })
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/FooService.BarService.Method.cs"),
            None
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/MasterData/MasterData.API/GrpcServices/MasterDataInfoGrpcService.cs"),
            None
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/MasterData/MasterData.API/GrpcServices/MasterDataInfoGrpcService.Employee.cs"),
            None
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/DemoPrintService.cs"),
            Some(BackendPathViolation::SeparatePrintService)
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Interfaces/IDemoPrintService.cs"),
            Some(BackendPathViolation::SeparatePrintService)
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/PrintService.cs"),
            None
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Interfaces/IPrintService.cs"),
            None
        );
    }
}

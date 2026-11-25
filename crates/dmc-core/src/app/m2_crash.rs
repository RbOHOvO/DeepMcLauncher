//! 分析和导出正式实例的崩溃证据，核对运行记录归属。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{m2_blocking, AppCore};
use crate::content::crash::{
    analyze_crash_for_run, export_crash_bundle_for_run, CrashAnalysisReport, CrashAnalyzeInput,
    CrashBundleExportResult, CrashBundleRequest, ModPackageMapping,
};
use crate::content::inspector::{inspect_instance, InspectionReport};
use crate::storage::{validate_id, AppDb};
use crate::types::ActiveRunRecord;
use crate::{DmcError, DmcResult};

impl AppCore {
    /// 以离线规则分析崩溃并用体检包名索引关联堆栈。
    pub async fn analyze_instance_crash(
        &self,
        instance_id: &str,
        exit_code: Option<i32>,
        run_id: Option<String>,
        extra_log_tail: Option<String>,
    ) -> DmcResult<CrashAnalysisReport> {
        let (request, _) = self.inspection_request(instance_id)?;
        let redactor = Arc::clone(&self.redactor);
        let db = Arc::clone(self.db()?);
        let instance_id = instance_id.to_owned();
        m2_blocking(move || {
            let run = load_run(&db, &instance_id, run_id.as_deref())?;
            let report = inspect_instance(&request)?;
            let root = request.mods_dir.with_file_name("");
            analyze_crash_for_run(
                &crash_input(root, run_id, exit_code, extra_log_tail, &report),
                &redactor,
                run.as_ref(),
            )
        })
        .await
    }

    /// 用同一份体检结果分析崩溃并导出全文件脱敏的黄金四件套 ZIP。
    pub async fn export_instance_crash_bundle(
        &self,
        instance_id: &str,
        run_id: Option<String>,
        exit_code: Option<i32>,
        output_zip_path: &Path,
    ) -> DmcResult<CrashBundleExportResult> {
        let (request, _) = self.inspection_request(instance_id)?;
        let output_zip_path = output_zip_path.to_owned();
        let redactor = Arc::clone(&self.redactor);
        let db = Arc::clone(self.db()?);
        let instance_id = instance_id.to_owned();
        m2_blocking(move || {
            let run = load_run(&db, &instance_id, run_id.as_deref())?;
            let report = inspect_instance(&request)?;
            let root = request.mods_dir.with_file_name("");
            let input = crash_input(root, run_id.clone(), exit_code, None, &report);
            let analysis = analyze_crash_for_run(&input, &redactor, run.as_ref())?;
            export_crash_bundle_for_run(
                &CrashBundleRequest {
                    instance_root: input.instance_root,
                    output_zip_path,
                    run_id,
                    exit_code,
                    analysis,
                    mods_report_text: Some(report.to_redacted_ai_compact_view(&redactor)),
                },
                &redactor,
                run.as_ref(),
            )
        })
        .await
    }
}

fn load_run(
    db: &AppDb,
    instance_id: &str,
    run_id: Option<&str>,
) -> DmcResult<Option<ActiveRunRecord>> {
    let Some(id) = run_id else {
        return Ok(None);
    };
    validate_id(id).map_err(|_| DmcError::invalid_params("Invalid crash evidence run_id"))?;
    let run = db.get_run(id)?;
    if run
        .as_ref()
        .is_some_and(|run| run.is_clone || run.instance_id != instance_id)
    {
        return Err(DmcError::sandbox_violation("运行标识不属于指定版本。"));
    }
    Ok(run)
}

fn crash_input(
    root: PathBuf,
    run_id: Option<String>,
    exit_code: Option<i32>,
    extra_log_tail: Option<String>,
    report: &InspectionReport,
) -> CrashAnalyzeInput {
    CrashAnalyzeInput {
        instance_root: root,
        run_id,
        exit_code,
        extra_log_tail,
        package_index: report
            .package_index
            .iter()
            .map(|entry| ModPackageMapping {
                mod_id: entry.mod_id.clone(),
                file_name: entry.file_name.clone(),
                packages: entry.top_level_packages.clone(),
                display_name: None,
            })
            .collect(),
    }
}

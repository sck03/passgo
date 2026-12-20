//! Explicit bounded history workflow; all reads/previews/commits remain in core.
use super::*;
use passgo_control::profile::Action;
pub(super) unsafe fn show(owner: HWND, path: std::path::PathBuf) {
    let window = owner as usize;
    std::thread::spawn(move || unsafe {
        workflow(window as HWND, path);
        PostMessageW(window as HWND, network_editor::HISTORY_DONE, 0, 0);
    });
}
unsafe fn workflow(owner: HWND, path: std::path::PathBuf) {
    unsafe {
        let result = network_editor::exchange(path.clone(), Action::History {});
        let entries = match result {
            Ok(r) if r.error.is_none() => r.explanation.unwrap_or_default(),
            _ => {
                MessageBoxW(
                    owner,
                    wide("无法读取历史；原配置未改变").as_ptr(),
                    wide("配置历史").as_ptr(),
                    MB_OK | MB_ICONERROR,
                );
                return;
            }
        };
        let Some(entries) = entries.as_array().filter(|v| !v.is_empty()) else {
            MessageBoxW(
                owner,
                wide("暂无历史。原位保存成功前会保留最多 8 份历史；新副本保留原文件。").as_ptr(),
                wide("配置历史").as_ptr(),
                MB_OK,
            );
            return;
        };
        for entry in entries.iter().take(8) {
            let Some(id) = entry["revision"].as_str() else {
                continue;
            };
            let choice = MessageBoxW(
                owner,
                wide(&format!(
                    "历史 {}\n是：预览并恢复；否：查看下一份；取消：关闭",
                    id
                ))
                .as_ptr(),
                wide("配置历史").as_ptr(),
                MB_YESNOCANCEL,
            );
            if choice == IDCANCEL {
                return;
            }
            if choice != IDYES {
                continue;
            }
            let preview = network_editor::exchange(
                path.clone(),
                Action::Restore {
                    revision: id.into(),
                    expected_revision: None,
                },
            );
            let preview = match preview {
                Ok(r) if r.error.is_none() => r.explanation.unwrap_or_default(),
                _ => {
                    MessageBoxW(
                        owner,
                        wide("预览失败或配置正被核心使用；请先断开并停止拥有该文件的后台实例。")
                            .as_ptr(),
                        wide("配置历史").as_ptr(),
                        MB_OK,
                    );
                    return;
                }
            };
            if preview["valid"] == false {
                MessageBoxW(
                    owner,
                    wide(
                        preview["impact"]["note"]
                            .as_str()
                            .unwrap_or("恢复依赖缺失，不能提交"),
                    )
                    .as_ptr(),
                    wide("恢复依赖").as_ptr(),
                    MB_OK | MB_ICONWARNING,
                );
                return;
            }
            if MessageBoxW(
                owner,
                wide(&format!(
                    "{}\n配置内认证信息会恢复；独立凭据库保持当前内容。确认替换？",
                    preview["impact"]["note"]
                        .as_str()
                        .unwrap_or("需要重新启动核心")
                ))
                .as_ptr(),
                wide("确认恢复").as_ptr(),
                MB_YESNO | MB_ICONWARNING,
            ) != IDYES
            {
                return;
            }
            let result = network_editor::exchange(
                path,
                Action::Restore {
                    revision: id.into(),
                    expected_revision: preview["revision"].as_str().map(str::to_owned),
                },
            );
            let ok = matches!(result,Ok(r) if r.error.is_none());
            MessageBoxW(
                owner,
                wide(if ok {
                    "历史配置已恢复。请关闭编辑器并重新读取，之后显式启动核心。"
                } else {
                    "恢复未确认。请重新读取状态；未自动重放操作。"
                })
                .as_ptr(),
                wide("配置历史").as_ptr(),
                MB_OK,
            );
            return;
        }
    }
}

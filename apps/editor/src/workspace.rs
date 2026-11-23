use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    net::TcpListener,
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

const ROOTS: [&str; 3] = [
    "apps/website/blog",
    "apps/website/docs",
    "software-docs/react-docs",
];

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    Tasks,
    CreateTask {
        name: String,
    },
    Articles {
        task: String,
    },
    Read {
        task: String,
        path: String,
    },
    Save {
        task: String,
        path: String,
        content: String,
        version: String,
    },
    Recover {
        task: String,
        path: String,
    },
    Draft {
        task: String,
        path: String,
        content: String,
        version: String,
    },
    CreateArticle {
        task: String,
        source: usize,
        name: String,
    },
    Image {
        task: String,
        path: String,
        name: String,
        data: String,
    },
    Preview {
        task: String,
    },
    PreviewStatus,
    StopPreview,
}

#[derive(Serialize, Deserialize)]
struct Task {
    id: String,
    name: String,
    branch: String,
}

struct Preview {
    child: Child,
    task: String,
    port: u16,
    log: PathBuf,
}

pub struct Editor {
    pub token: String,
    repo: PathBuf,
    data: PathBuf,
    preview: Option<Preview>,
    _lock: File,
}

fn run(dir: &Path, program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program).current_dir(dir).args(args).output()?;
    ensure!(
        output.status.success(),
        "{} 失敗：{}",
        program,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = NamedTempFile::new_in(path.parent().context("缺少上層目錄")?)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn create_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = NamedTempFile::new_in(path.parent().context("缺少上層目錄")?)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(())
}

impl Editor {
    pub fn open(repo: PathBuf, data: PathBuf) -> Result<Self> {
        ensure!(
            repo.join("apps/website/docusaurus.config.ts").is_file(),
            "請指定網站 repo"
        );
        fs::create_dir_all(&data)?;
        let data = data.canonicalize()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(data.join("editor.lock"))?;
        lock.try_lock_exclusive()
            .context("此資料目錄已有編輯器執行中")?;
        let source_file = data.join("source.json");
        if source_file.exists() {
            let source: PathBuf = serde_json::from_slice(&fs::read(&source_file)?)?;
            ensure!(source == repo, "此資料目錄屬於另一份來源 repo");
        } else {
            atomic_write(&source_file, &serde_json::to_vec(&repo)?)?;
        }
        fs::create_dir_all(data.join("tasks"))?;
        Ok(Self {
            token: Uuid::new_v4().to_string(),
            repo,
            data,
            preview: None,
            _lock: lock,
        })
    }

    fn task_dir(&self, id: &str) -> Result<PathBuf> {
        Uuid::parse_str(id)?;
        let dir = self.data.join("tasks").join(id);
        ensure!(dir.join("task.json").is_file(), "找不到寫作任務");
        Ok(dir)
    }

    fn article_path(&self, task: &str, relative: &str, existing: bool) -> Result<PathBuf> {
        let path = Path::new(relative);
        ensure!(
            path.components().all(|p| matches!(p, Component::Normal(_))),
            "文章路徑不合法"
        );
        ensure!(
            ROOTS.iter().any(|root| path.starts_with(root)),
            "文章超出內容目錄"
        );
        ensure!(
            matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("md" | "mdx")
            ),
            "只支援 md 和 mdx"
        );
        let repo = self.task_dir(task)?.join("repo").canonicalize()?;
        let full = repo.join(path);
        let resolved = if existing {
            full.canonicalize()?
        } else {
            full.parent().context("缺少文章目錄")?.canonicalize()?
        };
        ensure!(resolved.starts_with(&repo), "路徑超出工作目錄");
        // Resolve the content root independently to reject symlinks into another repo area.
        let root = ROOTS.iter().find(|root| path.starts_with(root)).unwrap();
        let allowed = repo.join(root).canonicalize()?;
        ensure!(
            allowed.starts_with(&repo) && resolved.starts_with(allowed),
            "路徑超出內容目錄"
        );
        Ok(full)
    }

    fn tasks(&self) -> Result<Value> {
        let mut tasks = Vec::new();
        for item in fs::read_dir(self.data.join("tasks"))? {
            let path = item?.path().join("task.json");
            if path.is_file() {
                tasks.push(serde_json::from_slice::<Task>(&fs::read(path)?)?);
            }
        }
        tasks.sort_by(|a, b| a.name.cmp(&b.name));
        let mut output = Vec::new();
        for task in tasks {
            let directory = self.task_dir(&task.id)?.join("repo");
            let mut item = serde_json::to_value(task)?;
            item["directory"] = json!(directory);
            output.push(item);
        }
        Ok(json!(output))
    }

    fn create_task(&self, name: String) -> Result<Value> {
        ensure!(
            !name.trim().is_empty() && name.chars().count() <= 120,
            "請輸入 1–120 字元的任務名稱"
        );
        let id = Uuid::new_v4().to_string();
        let branch = format!("codex/content/{id}");
        let base = self.data.join("tasks").join(&id);
        fs::create_dir(&base)?;
        let result = (|| {
            let target = base.join("repo");
            run(
                &base,
                "git",
                &[
                    "clone",
                    "--no-hardlinks",
                    "--branch",
                    "develop",
                    self.repo.to_str().context("repo 路徑編碼")?,
                    target.to_str().unwrap(),
                ],
            )?;
            let origin = run(&self.repo, "git", &["remote", "get-url", "origin"])?;
            run(&target, "git", &["remote", "set-url", "origin", &origin])?;
            run(&target, "git", &["switch", "-c", &branch])?;
            let docs = self.repo.join("software-docs");
            let source = if docs.join(".git").exists() {
                docs.to_string_lossy().into_owned()
            } else {
                "https://github.com/Bugofbook/software-docs.git".into()
            };
            run(
                &target,
                "git",
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "-c",
                    &format!("submodule.software-docs.url={source}"),
                    "submodule",
                    "update",
                    "--init",
                ],
            )?;
            let docs_remote = run(
                &target,
                "git",
                &[
                    "config",
                    "-f",
                    ".gitmodules",
                    "--get",
                    "submodule.software-docs.url",
                ],
            )?;
            run(
                &target.join("software-docs"),
                "git",
                &["remote", "set-url", "origin", &docs_remote],
            )?;
            run(
                &target,
                "git",
                &["config", "submodule.software-docs.url", &docs_remote],
            )?;
            run(
                &target.join("software-docs"),
                "git",
                &["switch", "-c", &branch],
            )?;
            fs::create_dir(base.join("drafts"))?;
            let task = Task { id, name, branch };
            atomic_write(&base.join("task.json"), &serde_json::to_vec(&task)?)?;
            Ok(json!(task))
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&base);
        }
        result
    }

    fn articles(&self, task: &str) -> Result<Value> {
        fn walk(dir: &Path, repo: &Path, output: &mut Vec<Value>) -> Result<()> {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                if entry.file_type()?.is_symlink() {
                    continue;
                }
                if entry.file_type()?.is_dir() {
                    walk(&entry.path(), repo, output)?;
                } else if matches!(
                    entry.path().extension().and_then(|v| v.to_str()),
                    Some("md" | "mdx")
                ) {
                    let path = entry.path();
                    let relative = path.strip_prefix(repo)?.to_string_lossy().into_owned();
                    output.push(
                        json!({"path":relative,"name":path.file_stem().unwrap().to_string_lossy()}),
                    );
                }
            }
            Ok(())
        }
        let repo = self.task_dir(task)?.join("repo");
        let mut output = vec![];
        for root in ROOTS {
            if repo.join(root).is_dir() {
                walk(&repo.join(root), &repo, &mut output)?;
            }
        }
        output.sort_by_key(|v| v["path"].as_str().unwrap_or_default().to_owned());
        Ok(json!(output))
    }

    fn draft_path(&self, task: &str, path: &str) -> Result<PathBuf> {
        Ok(self
            .task_dir(task)?
            .join("drafts")
            .join(format!("{}.json", hash(path.as_bytes()))))
    }

    pub fn stop_preview(&mut self) -> Result<()> {
        if let Some(mut preview) = self.preview.take() {
            #[cfg(unix)]
            {
                let _ = Command::new("kill")
                    .args(["-TERM", "--", &format!("-{}", preview.child.id())])
                    .status();
            }
            let _ = preview.child.kill();
            let _ = preview.child.wait();
        }
        Ok(())
    }

    fn preview(&mut self, task: &str) -> Result<Value> {
        if self.preview.as_ref().is_some_and(|p| p.task == task) {
            let status = self.preview_status()?;
            if status["state"] != "failed" {
                return Ok(status);
            }
        }
        self.stop_preview()?;
        let base = self.task_dir(task)?;
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let log = base.join("preview.log");
        let file = File::create(&log)?;
        let mut command = Command::new("sh");
        command.current_dir(base.join("repo")).args(["-c",
            "if [ ! -f node_modules/.bin/docusaurus ] || [ \"$(cat \"$EDITOR_INSTALL_STAMP\" 2>/dev/null)\" != \"$EDITOR_LOCK_HASH\" ]; then npm ci --legacy-peer-deps && printf '%s' \"$EDITOR_LOCK_HASH\" > \"$EDITOR_INSTALL_STAMP\" || exit; fi; exec node node_modules/@docusaurus/core/bin/docusaurus.mjs start apps/website --host 127.0.0.1 --port \"$EDITOR_PREVIEW_PORT\" --no-open"])
            .env("EDITOR_PREVIEW_PORT", port.to_string())
            .env("EDITOR_INSTALL_STAMP", base.join("installed-lock"))
            .env("EDITOR_LOCK_HASH", hash(&fs::read(base.join("repo/package-lock.json"))?)).env("BROWSER", "none")
            .stdout(file.try_clone()?).stderr(file).stdin(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let child = command.spawn()?;
        self.preview = Some(Preview {
            child,
            task: task.into(),
            port,
            log,
        });
        self.preview_status()
    }

    fn preview_status(&mut self) -> Result<Value> {
        let Some(preview) = &mut self.preview else {
            return Ok(json!({"state":"stopped"}));
        };
        let exit = preview.child.try_wait()?;
        let log = fs::read_to_string(&preview.log).unwrap_or_default();
        let tail: String = log
            .chars()
            .rev()
            .take(12000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        let ready = exit.is_none()
            && std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], preview.port)),
                std::time::Duration::from_millis(100),
            )
            .is_ok();
        Ok(
            json!({"state":if exit.is_some() {"failed"} else if ready {"ready"} else {"starting"},
            "task":preview.task,"url":format!("http://127.0.0.1:{}",preview.port),"log":tail}),
        )
    }

    pub fn execute(&mut self, request: Request) -> Result<Value> {
        match request {
            Request::Tasks => self.tasks(),
            Request::CreateTask { name } => self.create_task(name),
            Request::Articles { task } => self.articles(&task),
            Request::Read { task, path } => {
                let content = fs::read(self.article_path(&task, &path, true)?)?;
                Ok(json!({"version":hash(&content),"content":String::from_utf8(content)?}))
            }
            Request::Save {
                task,
                path,
                content,
                version,
            } => {
                let file = self.article_path(&task, &path, true)?;
                ensure!(
                    hash(&fs::read(&file)?) == version,
                    "檔案已由外部修改。請保留草稿並重新讀取比較"
                );
                atomic_write(&file, content.as_bytes())?;
                let draft = self.draft_path(&task, &path)?;
                let warning = if draft.exists() {
                    fs::remove_file(draft)
                        .err()
                        .map(|error| format!("文章已儲存，但恢復草稿清理失敗：{error}"))
                } else {
                    None
                };
                Ok(json!({"version":hash(content.as_bytes()), "warning":warning}))
            }
            Request::Draft {
                task,
                path,
                content,
                version,
            } => {
                self.article_path(&task, &path, true)?;
                atomic_write(
                    &self.draft_path(&task, &path)?,
                    &serde_json::to_vec(&json!({"content":content,"version":version}))?,
                )?;
                Ok(json!({"saved":true}))
            }
            Request::Recover { task, path } => {
                self.article_path(&task, &path, true)?;
                let draft = self.draft_path(&task, &path)?;
                Ok(if draft.exists() {
                    serde_json::from_slice(&fs::read(draft)?)?
                } else {
                    Value::Null
                })
            }
            Request::CreateArticle { task, source, name } => {
                ensure!(source < ROOTS.len(), "文章來源不合法");
                ensure!(
                    !name.is_empty()
                        && name.len() < 120
                        && name
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                    "檔名請使用英數字、- 或 _"
                );
                let relative = format!("{}/{}.mdx", ROOTS[source], name);
                let path = self.article_path(&task, &relative, false)?;
                create_file(&path, b"---\ntitle: Untitled\n---\n\n")?;
                Ok(json!({"path":relative}))
            }
            Request::Image {
                task,
                path,
                name,
                data,
            } => {
                let article = self.article_path(&task, &path, true)?;
                let extension = Path::new(&name)
                    .extension()
                    .and_then(|v| v.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                ensure!(
                    matches!(
                        extension.as_str(),
                        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif"
                    ),
                    "支援 PNG、JPEG、GIF、WebP、AVIF"
                );
                let bytes = BASE64_STANDARD.decode(data)?;
                ensure!(
                    !bytes.is_empty() && bytes.len() <= 10 * 1024 * 1024,
                    "圖片大小需介於 1 byte 和 10 MB"
                );
                let assets = article.parent().unwrap().join("assets");
                fs::create_dir_all(&assets)?;
                ensure!(
                    assets
                        .canonicalize()?
                        .starts_with(article.parent().unwrap().canonicalize()?),
                    "圖片目錄超出文章目錄"
                );
                let filename = format!("{}.{}", Uuid::new_v4(), extension);
                create_file(&assets.join(&filename), &bytes)?;
                Ok(json!({"markdown":format!("![圖片](./assets/{filename})")}))
            }
            Request::Preview { task } => self.preview(&task),
            Request::PreviewStatus => self.preview_status(),
            Request::StopPreview => {
                self.stop_preview()?;
                Ok(json!({"state":"stopped"}))
            }
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.stop_preview();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Editor, String) {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("source");
        fs::create_dir_all(repo.join("apps/website")).unwrap();
        fs::write(repo.join("apps/website/docusaurus.config.ts"), "").unwrap();
        let editor = Editor::open(repo, temp.path().join("data")).unwrap();
        let id = Uuid::new_v4().to_string();
        let base = editor.data.join("tasks").join(&id);
        for root in ROOTS {
            fs::create_dir_all(base.join("repo").join(root)).unwrap();
        }
        fs::create_dir(base.join("drafts")).unwrap();
        fs::write(
            base.join("task.json"),
            serde_json::to_vec(&Task {
                id: id.clone(),
                name: "test".into(),
                branch: "codex/content/test".into(),
            })
            .unwrap(),
        )
        .unwrap();
        (temp, editor, id)
    }

    #[test]
    fn raw_mdx_round_trip_and_conflict() {
        let (_temp, mut editor, task) = fixture();
        let path = "apps/website/docs/test.mdx".to_string();
        let raw =
            "---\r\ntitle: Test\r\ncustom: [one, two]\r\n---\r\nimport X from './X';\r\n<X />\r\n";
        let file = editor.article_path(&task, &path, false).unwrap();
        fs::write(&file, raw).unwrap();
        let loaded = editor
            .execute(Request::Read {
                task: task.clone(),
                path: path.clone(),
            })
            .unwrap();
        assert_eq!(loaded["content"], raw);
        editor
            .execute(Request::Save {
                task: task.clone(),
                path: path.clone(),
                content: raw.into(),
                version: loaded["version"].as_str().unwrap().into(),
            })
            .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), raw);
        fs::write(&file, "external").unwrap();
        assert!(
            editor
                .execute(Request::Save {
                    task,
                    path,
                    content: "overwrite".into(),
                    version: hash(raw.as_bytes())
                })
                .is_err()
        );
        assert_eq!(fs::read_to_string(file).unwrap(), "external");
    }

    #[test]
    fn recovery_survives_restart_and_save_clears_it() {
        let (_temp, mut editor, task) = fixture();
        let path = "apps/website/docs/test.mdx".to_string();
        fs::write(editor.article_path(&task, &path, false).unwrap(), "old").unwrap();
        editor
            .execute(Request::Draft {
                task: task.clone(),
                path: path.clone(),
                content: "draft".into(),
                version: hash(b"old"),
            })
            .unwrap();
        let repo = editor.repo.clone();
        let data = editor.data.clone();
        drop(editor);
        let mut editor = Editor::open(repo, data).unwrap();
        assert_eq!(
            editor
                .execute(Request::Recover {
                    task: task.clone(),
                    path: path.clone()
                })
                .unwrap()["content"],
            "draft"
        );
        editor
            .execute(Request::Save {
                task: task.clone(),
                path: path.clone(),
                content: "draft".into(),
                version: hash(b"old"),
            })
            .unwrap();
        assert!(
            editor
                .execute(Request::Recover { task, path })
                .unwrap()
                .is_null()
        );
    }

    #[test]
    fn rejects_traversal_duplicate_creation_and_unsupported_images() {
        let (_temp, mut editor, task) = fixture();
        assert!(
            editor
                .article_path(&task, "apps/website/docs/../../package.mdx", false)
                .is_err()
        );
        assert!(
            editor
                .article_path(&task, "/tmp/escape.mdx", false)
                .is_err()
        );
        let create = || Request::CreateArticle {
            task: task.clone(),
            source: 1,
            name: "new".into(),
        };
        editor.execute(create()).unwrap();
        assert!(editor.execute(create()).is_err());
        assert!(
            editor
                .execute(Request::Image {
                    task,
                    path: "apps/website/docs/new.mdx".into(),
                    name: "bad.svg".into(),
                    data: BASE64_STANDARD.encode(b"<svg/>")
                })
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape() {
        use std::os::unix::fs::symlink;
        let (temp, editor, task) = fixture();
        let outside = temp.path().join("outside.mdx");
        fs::write(&outside, "outside").unwrap();
        let link = editor
            .task_dir(&task)
            .unwrap()
            .join("repo/apps/website/docs/link.mdx");
        symlink(outside, link).unwrap();
        assert!(
            editor
                .article_path(&task, "apps/website/docs/link.mdx", true)
                .is_err()
        );
    }
}

# 本機文章工作室

Rust 服務提供文章讀寫、獨立 Git clone、圖片匯入及 Docusaurus 預覽。瀏覽器介面使用原生 HTML/CSS/JavaScript。後續可將服務邏輯接到桌面 WebView 或 MCP。

## 啟動

驗證環境使用 Rust 1.94.1。啟動需要 Rust 工具鏈、Node.js 24.15 以上的 24.x、npm、Git。第一版的預覽程序使用 Unix shell 和 process group，適用 Linux/macOS。

從主 repo 根目錄執行：

```sh
cargo run --manifest-path apps/editor/Cargo.toml -- --repo .
```

開啟 http://127.0.0.1:4310 。也可以執行 `npx nx serve editor`。

可選參數：

```sh
cargo run --manifest-path apps/editor/Cargo.toml -- \
  --repo /absolute/path/to/bugofbook.github.io \
  --data /absolute/path/to/editor-data \
  --port 4310
```

服務綁定 loopback。預設資料目錄為 repo 內已忽略的 `.editor-data/`。每次啟動會產生 API token，同一份資料目錄由檔案鎖保護。

## 寫作流程

1. 輸入任務名稱並建立。服務從指定 repo 的本機 `develop` 建立獨立 clone 和 `codex/content/<任務 UUID>` 分支，並初始化該 commit 鎖定的私有文件子模組。開始前可先同步本機 develop。
2. 從列表開啟文章，或選擇部落格、站內文件、React 筆記新增 MDX。新增名稱使用英數字、連字號或底線。
3. 編輯完整 MDX，包含 frontmatter、import 和 JSX。加入圖片會存到文章旁的 `assets/`，並插入相對引用。
4. 「儲存文章」寫入任務 clone。背景恢復草稿另外保存到任務資料目錄，瀏覽器也保留尚未送出的內容。重新開啟文章時可查看並套用草稿。
5. 「啟動預覽」首次會在該任務執行 `npm ci --legacy-peer-deps`，接著啟動 Docusaurus。日誌區顯示啟動與編譯訊息，就緒後可開啟預覽頁。文章網址欄可填入 frontmatter slug 對應的實際網址。
6. 停止預覽可釋放 Node 程序。切換預覽任務會停止前一個預覽。以 Ctrl+C 結束編輯器時會停止預覽。

每個 clone 有獨立的依賴與 Git 狀態。Docusaurus 預覽會執行任務中的 MDX/網站程式碼，並消耗額外的 Node 記憶體。第一次安裝需要 npm 網路存取；文件子模組缺少本機物件時需要 GitHub 讀取權限。

## 儲存與衝突

儲存比對開啟文章時的 SHA-256 版本，偵測到外部修改會回報錯誤並保留恢復草稿。可「重新讀取」取得磁碟版本，再透過「查看恢復草稿」比較、整合內容。原文以 UTF-8 完整讀寫，使用同目錄暫存檔替換，保留換行格式和未知 frontmatter 欄位。

每個任務位於 `<data>/tasks/<UUID>/`：

- `repo/` 是可直接用 Git 和外部 agent 操作的工作目錄。
- `task.json` 保存名稱和分支。
- `drafts/` 保存尚未儲存的恢復內容。
- `preview.log` 保存最近一次預覽的程序輸出。

任務目錄會跨啟動保留。需要移除時，先停止預覽、檢查主 repo 和文件子模組的未提交變更，再自行清理任務目錄。

## 後續提交

第一階段的介面提供儲存與預覽。完成文章後，可在任務 `repo/` 使用 Git 檢查與提交，再依主 repo 的 AGENTS.md 整合回 develop。React 筆記先在文件 repo 提交、推送，再提交主 repo 的子模組指標。GitHub Pages 發布沿用 develop → master 的 `--no-ff` 合併流程。

## 驗證

```sh
cargo fmt --manifest-path apps/editor/Cargo.toml -- --check
cargo test --manifest-path apps/editor/Cargo.toml
cargo clippy --manifest-path apps/editor/Cargo.toml -- -D warnings
```

Rust 內容操作集中在 `src/workspace.rs`，HTTP 在 `src/main.rs`。後續 MCP 可呼叫相同操作，沿用內容版本比對與任務隔離。

# RTools 仓库开发与发版规则

## 版本迭代规范

- **每次更新默认只迭代一个小版本（Patch +1）**：例如 `0.2.1` → `0.2.2` → `0.2.3`。
- 除非用户明确要求升级次版本（minor，如 `0.3.0`）或主版本（major，如 `1.0.0`），否则不要跳过小版本号。
- 发版步骤：
  1. 修改根目录 `Cargo.toml` 中 `[workspace.package].version` 为下一个小版本。
  2. 运行 `cargo test --workspace` 确保测试通过并同步更新 `Cargo.lock`。
  3. 提交代码到 `main` 分支，打对应标签 `vX.Y.Z` 并推送（`git push origin main vX.Y.Z`），由 GitHub Actions 自动构建并发布 Windows Release。

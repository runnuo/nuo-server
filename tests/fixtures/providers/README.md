# Provider 测试样本

单元测试只解析并验证清单。集成测试在临时目录中组装插件，使用正式加载器计算摘要并验证准入规则。普通构建不扫描此目录。

在 Server 根目录运行以下命令验证真实 WASM 模块。

```sh
rustup target add wasm32-unknown-unknown
bash tests/fixtures/providers/build-wasm.sh
cargo nextest run --locked --workspace --run-ignored only -E 'binary(integration) | test(regression_guests_open_in_server_sandbox)'
```

构建产物在 `target/fixture-wasm/`。缺少声明的模块会导致测试失败。每个生产插件由独立的 `nuo-provider-<id>` 仓库维护。

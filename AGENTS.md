# CAOS 开发指南

CAOS 是运行在 x86_64 设备上的离线证书颁发系统。修改前先读 `README.md`，按任务查看对应模块。

- `caos-ca/` 包含 Rust 命令行工具。修改签发、吊销或校验逻辑时，补充成功和失败场景的测试。
- `caos-buildroot/` 包含系统镜像配置。构建和验收统一使用根目录的 `manage.sh`。
- 命令用法或操作流程有变化时，同步更新相关 README 和 `docs/` 下的文档。

## 安全约束

- 保持目标系统离线，内核禁用网络栈（`CONFIG_NET=n`），根文件系统不引入网络客户端或远程登录服务。
- CA 私钥保存在加密数据分区 `CAOSDATA`。禁止将私钥或口令写入仓库、镜像、日志或交换分区 `CAOSPUBLIC`。
- 测试使用临时数据。未经用户明确授权并核对目标设备，不执行烧录或格式化。

## 验证改动

修改 Rust 代码后，在 `caos-ca/` 下运行以下命令。

```bash
cargo fmt --all -- --check
cargo clippy --target x86_64-unknown-linux-musl -- -D warnings
cargo test --release --locked --target x86_64-unknown-linux-musl
```

修改镜像配置后，按 `docs/build.md` 准备环境，在仓库根目录依次运行 `./manage.sh doctor`、`./manage.sh build` 和 `./manage.sh verify`。

交付时说明改动和验证结果。如果有检查未运行，注明原因。

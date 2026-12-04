# caos-ca

CAOS 气隙证书颁发系统的命令行工具：在没有网络栈的机器上离线完成根 CA / 中间 CA 初始化、终端证书签发、CSR 签名、吊销、证书与私钥导出、完整性校验。产物是静态链接的 `x86_64-unknown-linux-musl` ELF，作为 `/usr/bin/caos-ca` 装入 CAOS 镜像。

## 构建

构建机为 x86_64 Linux。需要 Rust 1.88+、`x86_64-unknown-linux-musl` target 和 `musl-gcc`（`ring` 的 C/汇编必须用 musl 工具链编译）：

```bash
rustup target add x86_64-unknown-linux-musl
sudo apt-get install musl-tools
cargo build --release --locked
cargo test --locked
cargo clippy --release --locked -- -D warnings
```

`.cargo/config.toml` 已固定构建 target、静态链接参数和 musl C 编译器，直接 `cargo build --release` 即可。可执行文件位于 `target/x86_64-unknown-linux-musl/release/caos-ca`。

`caos-ca -V` 输出构建身份：`<tag> Commit <7 位提交哈希> (<UTC 构建时间>)`。`HEAD` 无 tag 或无 Git 元数据时相应字段省略；构建时间始终存在。该命令不读取配置文件，也不需要数据分区。完整镜像构建（含 Buildroot）见 [../docs/build.md](../docs/build.md)。

## 配置

默认读取 `/etc/caos-ca/config.toml`（镜像中为只读 `0444`）：

```toml
ca_name = "CAOS"
data_dir = "/mnt/ca-data"
runtime_dir = "/run/caos-ca"
```

`runtime_dir` 可省略，默认 `/run/caos-ca`，用于存放运行锁。`data_dir` 和 `runtime_dir` 必须是绝对路径。开发或测试时用 `--config <FILE>` 覆盖默认路径。

`data_dir` 必须先挂载且为空；`init` 会拒绝在里面已有 CA 文件或非空 `db/` 目录的目录上初始化。

## 命令

所有命令都接受全局选项 `--config <FILE>`。

| 命令 | 作用 |
| --- | --- |
| `init` | 创建根 CA 与中间 CA；交互式设置根私钥口令（至少 12 字符）。每个数据目录只能执行一次。 |
| `issue --cn <NAME> [--san <DNS/IP>]...` | 用中间 CA 签发终端证书并生成密钥对；`--san` 可重复，接受 DNS 名称或 IP。 |
| `sign --csr <FILE> --out <PATH>` | 用中间 CA 签发 CSR 中的公钥；私钥留在申请方。`--out` 必须不存在。 |
| `list` | 列出已签发证书的序列号、CN、到期时间和状态。 |
| `revoke --serial <HEX>` | 按序列号吊销证书。 |
| `export <SERIAL> <PATH> [--key <PATH>]` | 导出已签发证书的 PEM；`--key` 同时导出本机生成的私钥。两个目标文件都必须不存在。 |
| `verify` | 校验完整性清单、证书链、密钥匹配、文件权限、审计链和系统时钟。 |

`sign` 只签终端证书：序列号、有效期、KU/EKU 与 `issue` 一致；CSR 必须自签名有效，CN 必填且唯一，SAN 只接受 DNS 名称与 IP，请求成为 CA、请求签发/吊销权限或携带其他扩展的 CSR 会被拒绝。签发记录的 `key_source` 为 `csr`，`issued/` 下不写 `.key`。

序列号接受 `0x` 前缀、冒号和空格，内部统一为 32 位小写十六进制；宽于 128 位的值会被拒绝。

状态取值：`active`（未吊销且未到期）、`expired`（未吊销但已到期）、`revoked`（在吊销列表中）。过期或已吊销证书仍可导出，`export` 会打印警告；成功导出不代表证书当前有效。

命令参数和实际输出示例见 [../docs/operations.md](../docs/operations.md#日常操作)。

## 数据目录

```
<data_dir>/db/
├── root-ca.crt                 # 根证书
├── root-ca.key.enc             # 根私钥（Argon2id + ChaCha20-Poly1305，0600）
├── intermediate-ca.crt         # 中间证书
├── intermediate-ca.key         # 中间私钥（0600）
├── metadata.json               # CA 信息与签发记录（0600）
├── revoked.json                # JSON 吊销列表（0600）
├── integrity.json              # 静态 CA 文件的 SHA-256 清单（0600）
└── issued/
    ├── <32-hex-serial>.crt     # 终端证书
    └── <32-hex-serial>.key     # 终端私钥（0600；CSR 签发的证书没有此文件）
<data_dir>/audit/audit.jsonl    # append-only JSONL 审计日志（0600）
```

私钥、元数据和审计日志要求无 group/other 访问权限；`verify` 会检查这些权限。

## 安全机制

- 根私钥用 Argon2id（64 MiB / 3 次迭代 / 1 lane）派生密钥，经 ChaCha20-Poly1305 加密后落盘；中间私钥保存在已解锁的加密数据分区。口令不写入数据分区或仓库。
- 序列号来自系统 CSPRNG 的 128 位随机值，签发前对全部已知序列号查重。终端证书有效期 365 天，且不超过中间 CA 的到期时间。
- `integrity.json` 记录根/中间证书、根私钥密文、中间私钥、元数据和吊销列表的哈希与大小；签发和吊销都会刷新它。
- `audit.jsonl` 是 SHA-256 哈希链，`init`、`issue`、`sign-csr`、`revoke`、`export-key` 各追加一条记录；`verify` 校验整条链、时间戳单调性和未来时间。
- 进程启动时设置 `umask 077`、禁用 core dump、关闭 dumpable；私钥材料存放在 `mlock` 的缓冲区中并在释放前擦除。
- `list` / `verify` 取共享锁，`init` / `issue` / `sign` / `revoke` / `export` 取排他锁（`export` 导出私钥时要写审计链）。

完整语义与边界见 [../docs/security-model.md](../docs/security-model.md)。

## 复验

```bash
cargo test --locked                  # 单元测试
cargo clippy --release --locked -- -D warnings
caos-ca verify                       # 在初始化后的 CA 机器上校验
```

`verify` 通过时打印系统时间、根/中间 CA 主体、已签发/吊销数量与审计链状态；任何一步失败都以非零退出码返回，并在 `caos-ca: error:` 后给出原因。逐项检查方法见 [../docs/verification.md](../docs/verification.md)。

## 许可

GPL-2.0-only，见 [../LICENSE](../LICENSE)。

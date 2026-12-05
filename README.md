# PON / ONU 一键管理与备份恢复插件（OpenWrt · Rust）

一个用 Rust 编写的 OpenWrt 插件，面向两组 Airoha PON 用户态软件包：

- **PON**：[pbs05/openwrt-pon-userspace](https://github.com/pbs05/openwrt-pon-userspace)
- **ONU**：[naoki66/OpenWrt_ONU_CONFIG](https://github.com/naoki66/OpenWrt_ONU_CONFIG)

提供五件事，在 LuCI 一个页面里形成闭环：

1. **实时 PON 状态**：读取上游 `ponctl` / `pondctl`，显示链路状态、线路模式、光信号、收发光功率、温度、认证状态、数据通路，可一键刷新。
2. **一键上网配置**：填入 SN、LOID、设备 ID、软硬件版本、VLAN、PPPoE 账号，自动完成配置并重启 PON 链路。
3. **链路控制与诊断**：一键重启 PON 链路、收集并下载诊断包（与上游诊断页同一入口）。
4. **完整备份 / 恢复**：把"能直接上网"所需的全部配置打包，换机或刷机后一键还原。
5. **在线自更新**：从 GitHub Releases 检查并更新本插件自身（SHA-256 校验后安装）。

---

## 它到底备份什么

你的上网流程是：在 PON/ONU 插件里配置 SN/LOID/设备 ID/版本，在「网络」里建 VLAN 802.1Q 设备（基础设备 `pon0`），在 WAN 口配置 PPPoE 账号并绑定到该 VLAN，保存后到 PON 诊断页重启 PON 链路。这跨越了多个配置文件，因此备份覆盖：

| 内容 | 配置文件 | 说明 |
| --- | --- | --- |
| PON 身份 | `/etc/config/pon` | SN、LOID、设备 ID、硬件/软件版本（OMCI + OAM 都写） |
| 上网网络 | `/etc/config/network` | VLAN 802.1Q 设备（`pon0`）、WAN 的 PPPoE 账号/密码 |
| 防火墙 | `/etc/config/firewall` | WAN 区域、伪装等 |
| 业务配置 | `/etc/config/iptv`、`onu-internet`、`onu-iptv`、`onu-voice` | 按所选插件系列纳入 |
| 诊断配置 | `/etc/config/airoha-pon-debug` | 抓包/诊断开关 |
| 板级身份 | `/etc/board.json` 声明的 `pon_data` 镜像 | SN/MAC 与校准数据（通过 `airoha-pon-data` 读取） |

备份包是 `tar.gz`，内含 `manifest.json`（每个文件的 SHA-256 与大小），恢复前逐项校验，防止篡改和损坏。

**跨版本兼容**：pbs05 的 PON 版 `airoha-pon-data` 只有 `list`/`write`，没有 `read`；naoki66 的 ONU 版才有 `read`。本插件随包安装自带的 `/usr/libexec/pon-onu-backup-identity`（照搬上游 NAND/UBI 定位与读取逻辑，含坏块处理），因此**两组插件都能完整备份板级身份镜像**，不依赖上游是否提供 read。恢复写入仍用上游 `airoha-pon-data write`（两版都支持）。

> 密码以 UCI 明文保存（OpenWrt 原生 PPPoE 就是如此），备份包请妥善保管。

---

## 目录结构

```
.
├── pon-onu-backup/                  # Rust 后端 + OpenWrt 包
│   ├── Makefile                     # rust-package.mk 交叉编译
│   ├── files/
│   │   ├── pon-onu-backup.config    # 默认 UCI 配置（更新源）
│   │   └── pon-onu-backup-identity  # 通用板级身份读取 helper
│   └── src/
│       ├── Cargo.toml / Cargo.lock
│       └── src/
│           ├── main.rs              # CLI（JSON 输出）
│           ├── lib.rs
│           ├── target.rs            # PON/ONU 各系列的配置清单
│           ├── platform.rs          # 平台抽象 + OpenWrt 实现 + Mock
│           ├── uci.rs               # UCI 配置读写
│           ├── provision.rs         # 一键上网配置
│           ├── status.rs            # 实时状态 / 链路重启 / 诊断
│           ├── snapshot.rs          # 备份 / 恢复 / 回滚
│           ├── archive.rs           # 安全 tar.gz 打包解包
│           ├── manifest.rs          # 清单与完整性校验
│           ├── update.rs            # GitHub Release 自更新
│           └── error.rs
└── luci-app-pon-onu-backup/         # LuCI 界面
    ├── Makefile
    ├── htdocs/.../view/pon-onu-backup/
    │   ├── main.js                  # 配置 / 备份 / 恢复 / 更新页面
    │   └── style.css
    ├── po/zh_Hans/pon-onu-backup.po # 简体中文
    └── root/usr/share/
        ├── luci/menu.d/...          # 菜单
        └── rpcd/acl.d/...           # 权限
```

---

## 一键安装 / 一键卸载（推荐）

在 OpenWrt 设备上，一条命令打开**交互菜单**（数字选择，安装/卸载/状态/下载都在里面）：

```sh
wget -qO- https://raw.githubusercontent.com/likz0421/openwrt-pon-onu-backup/main/install.sh | sh
```

菜单会先显示设备架构、包管理器、已安装状态，然后：

```
  1) 安装 / 更新插件
  2) 卸载插件          → 子菜单：保留配置 / 彻底清除 / 只卸 LuCI / 只卸 CLI
  3) 查看当前状态与版本
  4) 下载安装包到本地（离线备用）
  5) 查看使用说明
  0) 退出
```

> 管道方式（`wget | sh`）下脚本从 `/dev/tty` 读取你的数字选择，所以能正常交互。

也可跳过菜单、直接用命令行参数（自动化/一键调用）：

```sh
sh install.sh --install --yes            # 静默安装/更新
sh install.sh --uninstall --purge        # 卸载并清除配置与备份
sh install.sh --status                   # 只看状态
sh install.sh --download                 # 只下载不安装
sh install.sh --local ./a.apk ./b.apk    # 离线安装本地包
```

独立的卸载脚本仍然保留（默认保留配置与备份）：

```sh
wget -qO- https://raw.githubusercontent.com/likz0421/openwrt-pon-onu-backup/main/uninstall.sh | sh
sh uninstall.sh --purge      # 可选：连备份和配置一起删
```

install.sh 要点：

- 优先读 `/etc/openwrt_release` 的 `DISTRIB_ARCH` 识别架构（最准确，避免把 `aarch64_generic` 误判成 `aarch64_cortex-a53`），读不到才回退 CPU 信息；从 Release 选对应包；
- **国内访问**：先直连 GitHub，失败后依次切换 ghproxy / ghfast / gh-proxy 等镜像；
- **下载强校验**：按 GitHub 公布的 `size` + `sha256` 逐包校验，被镜像截断/篡改的包一律拒绝。解析兼容单行与多行 JSON（部分国内镜像会返回美化后的多行 JSON）；
- 支持 `--repo` / `--tag` / `--arch` / `--mirror`（自定义镜像）/ `--no-mirror` / `--yes` / `--dry-run`；
- **自动识别包管理器**：OpenWrt 24.10+/SNAPSHOT 用 apk（`.apk`），旧版用 opkg（`.ipk`），按设备上实际命令选择；也可 `PKG_MANAGER=apk|opkg` 强制指定。

> **前提**：仓库的 GitHub Releases 里必须有编译好的 `.ipk` 和 `.apk`（由 `.github/workflows/release.yml` 在打 tag 时同时构建）。发布步骤见 [docs/PUBLISH.md](docs/PUBLISH.md)。

**菜单位置**：LuCI → 网络 → PON/ONU 备份管理。

---

## 从源码编译安装

把本目录放进 OpenWrt 源码树的 `package/`（两个包并列），然后：

```sh
make menuconfig   # Network → PON → pon-onu-backup, luci-app-pon-onu-backup
make -j$(nproc)
```

依赖：`rust/host`（仅编译期）、`jshn`、`jsonfilter`、`luci-base`。
插件依赖的 `airoha-pon-data` / `airoha-pon-debug` 来自两组上游软件包。

---

## CLI 用法

所有命令输出一个 JSON 对象（`ok:true/false`），便于脚本调用。

```sh
# 查看状态
pon-onu-backup status

# 一键配置（参数为 JSON）
pon-onu-backup provision --config '{
  "serial_number":"ABCD12345678",
  "loid":"88888888",
  "loid_password":"",
  "equipment_id":"MYONU",
  "model":"",
  "hardware_version":"V1.0",
  "software_version":"V2.0",
  "mode":"xgpon",
  "uplink":"pon0",
  "vlan_id":100,
  "pppoe_username":"user123",
  "pppoe_password":"pass123",
  "mtu":1492
}'

# 实时状态 / 链路重启 / 诊断包
pon-onu-backup link status
pon-onu-backup link restart
pon-onu-backup diagnose

# 备份 / 列出 / 恢复 / 删除
pon-onu-backup backup --target all --name before-flash
pon-onu-backup list
pon-onu-backup restore before-flash.tar.gz --target all
pon-onu-backup restore before-flash.tar.gz --target all --skip-identity   # 仅恢复配置（换机时用）
pon-onu-backup delete before-flash.tar.gz

# 自更新
pon-onu-backup update check
pon-onu-backup update install
```

`--target` 取 `pon` / `onu` / `all`。恢复时若备份系列与当前选择不同，需要加 `--force-target`。

**换机恢复请加 `--skip-identity`**（LuCI 里取消勾选「恢复板级身份」）：板级身份镜像是 SN/MAC 与光校准数据，属于单台设备。把它复制到另一台设备会与 OLT 注册冲突，通常只应在本机刷机后恢复。

---

## 一键配置做了什么

1. 校验 SN（16 位十六进制或 4 字符厂商码 + 8 位十六进制）、LOID、VLAN（1-4094）、PPPoE 账号、MTU 等。
2. 把身份写入 `/etc/config/pon` 的 `xpon` / `omci` / `oam` 段（OMCI 与 OAM 都写，切换模式不丢身份）。
3. 在 `/etc/config/network` 建名为 `ct-wanup_<VLAN>` 的 802.1Q 设备（`ifname=pon0`、`vid=<VLAN>`），把 `wan` 改为 `proto=pppoe` 并绑定该设备，同时停用 `wan6` 避免第二个 DHCPv6 客户端。
4. 写入前把原始 `pon`/`network` 存到 `/tmp/pon-onu-backup/provision/<时间戳>/`。
5. 调用 `/usr/libexec/airoha-pon-debug restart` 重启 PON 链路（与 PON 诊断页的重启按钮同一入口），再 `/etc/init.d/network restart` 让 PPPoE 重新拨号。
6. 任一步失败都会自动回滚已写入的 UCI 文件。

> 设备名 `ct-wanup_<VLAN>` 与 naoki66 ONU 插件的 `internet-apply` 约定一致，两者共存不会争抢设备名。

---

## 自更新

- 更新源来自 `/etc/config/pon-onu-backup` 的 `repo`（默认 `likz0421/openwrt-pon-onu-backup`，fork 后改成自己的仓库）。
- 通过系统 HTTPS 下载器（`uclient-fetch` / `wget` / `curl`）读取 GitHub Releases。
- **国内访问**：先直连 GitHub，失败后按 `mirror` 项依次切换加速镜像（内置 ghproxy / ghfast / gh-proxy）。在 `/etc/config/pon-onu-backup` 设 `option mirror 'https://你的镜像/https://github.com/'` 可自定义，设为 `direct` 关闭镜像。
- LuCI「在线更新」区的 **检查更新 / 安装更新** 两个按钮即调用此功能，无需命令行。
- 仅当远端版本（去除 `v` 前缀后按版本号比较）高于当前版本才安装。
- 按设备包管理器选 `.ipk`（opkg）或 `.apk`（apk），下载后校验 GitHub 公布的 `sha256:` 摘要和文件大小，再安装。
- 一次更新会安装 Release 里的**全部对应格式包**（CLI 包 + LuCI 包），避免只更新一半。
- 没有公布 SHA-256 的资产一律拒绝安装。

---

## 安全设计

- UCI 配置与身份镜像在写入前完成解析、序列化和 SHA-256 校验，避免半成品状态。
- 归档解包拒绝路径穿越、绝对/嵌套路径、符号链接、设备文件、重复成员，限制单文件 16 MiB / 总量 64 MiB / 最多 256 个成员。
- 恢复时先存回滚副本；UCI 写入失败自动回滚，身份写入失败同样会把 UCI 一并回滚，让设备停在一致状态而不是"新配置 + 半写身份"。
- 所有外部命令通过参数数组直接调用，不经过 shell，杜绝命令注入。
- 接口名、目标名、文件名、资产名均做白名单校验。

---

## 验证

Rust 核心有 57 个单元测试，覆盖备份/恢复往返、失败回滚、完整性校验、UCI 解析（含带空格的值与匿名 section）、一键配置、状态采集、镜像拼接/回退、包管理器检测与版本比较。

**安装包真实验证**（不是只自查格式）：GitHub Actions 自动构建出 8 个包（2 架构 × ipk/apk × CLI/LuCI）。从 Release 实际下载 x86_64 的两个 apk，用真实的 apk-tools（`apk add --allow-untrusted`）安装 —— 0 错误，二进制正常运行，CLI 与 LuCI 的 7 个文件全部就位；ipk 按 OpenWrt 官方产物结构逐字段解析核对一致。aarch64 包由 cross 交叉编译为静态二进制后打包，已验证构建流程。

> **apk 格式必须是 v3**：OpenWrt SNAPSHOT / 24.10+ 的 apk 用 **v3 格式**（`ADBd` 魔数）。早期版本误用 Alpine abuild 生成的 **v2 格式**（gzip 三段），在设备上报 `v2 package format error`。现改为用 apk-tools 3.x 的 `apk mkpkg` 生成 v3 包（v1.0.8 起），与官方包格式一致，已实测可安装。旧版设备（opkg）继续用 `.ipk`，不受影响。

真实二进制的端到端验证（隔离根目录，跑的是与固件中相同的二进制）：

- **带空格/引号的 UCI 值**（`option dns '8.8.8.8 1.1.1.1'`、`option password 'p w 1'`）经过一键配置后逐字节保留，未被截断或双重转义；
- **匿名 `config device`**（`option name 'X'`）被就地更新而不是重复创建，旧 VLAN 设备被清理，最终只有一个 device 段；
- **首次安装**、`/tmp/pon-onu-backup` 尚未创建时，`list` 与 `status` 正常返回空列表而不是报错；
- 备份 → 篡改配置 → 恢复后 SHA-256 与原始完全一致，SN/LOID/PPPoE/VLAN 全部还原；
- 篡改备份包、路径穿越归档均被拒绝；
- 板级身份镜像（4096 字节）成功纳入备份；
- 状态页按 `ponctl` 的真实分组结构（`line` / `frontend` / `datapath`）渲染，逐项有值。

修复记录（相对上一版）：

1. UCI 解析原按空白切分，会把 `option dns '8.8.8.8 1.1.1.1'` 截成 `'8.8.8.8` 并在写回时二次转义，导致一键配置写坏 `network` —— 改为引号感知的分词器。
2. 备份目录不存在时 `list`/`status` 直接失败，LuCI 首屏 `Promise.all` 整体 reject —— 缺失目录按空列表处理。
3. LuCI ACL 缺 `ubus.file exec`，`fs.exec` 全部被拒、按钮点了没反应 —— 补齐 read/write 两组权限。
4. 匿名 `config device` 因只认 section 名而无法识别/删除，会重复创建设备 —— 统一按 `effective_name` 匹配。
5. 一键配置把 LOID 密码写进 `registration_id`（上游要求 72 位 hex），会被驱动拒绝 —— 改为不写该字段，凭据只进 OMCI/OAM。
6. 身份写入失败时只回滚身份却声称"UCI 已回滚" —— 现在 UCI 与身份一起回滚，提示如实。
7. 自更新只装第一个包，LuCI 包不更新 —— 改为安装 Release 内全部对应格式包，全部校验通过才开始装。
8. 状态页按扁平字段读取 `ponctl` 输出，实际是分组嵌套，导致整页显示 " - " —— 按真实结构重写渲染。
9. 只支持 opkg/ipk —— 增加 apk（OpenWrt 24.10+/SNAPSHOT）支持：安装、卸载、自更新自动检测包管理器并选 `.apk`/`.ipk`。

```sh
cd pon-onu-backup/src
cargo test          # 全部单元测试
cargo build --release
```

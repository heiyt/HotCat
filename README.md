<div align="center">
  <img src="hotcat.svg" width="136" alt="热猫">
  <h1>HotCat · 热猫</h1>
  <p><strong>一只住在 Linux 开发板上的语音助手</strong></p>
  <p>Rust · Linux ARM64 · SQLite · v1.4.2</p>
  <p><a href="#快速开始">快速开始</a> · <a href="GUIDE.md">使用指南</a> · <a href="ARCHITECTURE.md">架构设计</a> · <a href="CHANGELOG.md">版本记录</a></p>
</div>

热猫在香橙派等 Linux ARM64 设备上运行。接上麦克风和扬声器就能用语音交流，也可以从电脑或手机打开管理页，查看记忆、任务和文件。只用文字时无需声卡，对话、记忆和任务也不依赖机器人控制板。

> **第一次使用**　先配置一个对话模型，用文字试问一句。需要经典语音时，再配置识别和合成。
>
> **从旧版升级**　先停服，备份整个数据目录和旧程序。参见[升级与故障排查](GUIDE.md#升级与故障排查)。

## 试着对热猫说

| 你说 | 去哪里看结果 |
| --- | --- |
| “记住，我更喜欢简短的回答。” | [记忆](GUIDE.md#管理记忆)里能看到保存的原文，还能核对可能冲突的信息 |
| “查一下系统状态，保存为 设备状态.md。” | 聊天中查看[执行回执](GUIDE.md#回复与执行记录)，成功后可以从附件或[工作区](GUIDE.md#保存和下载)下载 |
| “每天晚上十点，把音量调到 20%。” | [任务中心](GUIDE.md#任务中心)里查看下次执行时间和历史结果 |
| “用复杂模型，帮我分析一下这份报错。” | 在“设备”页确认实际使用的模型和选择原因 |

以上示例使用经典模式。文件、记忆和设备操作受当前身份、工具权限及主机能力限制。实体控制器仍需配套固件，目前已验证模拟串口。

## 它怎样完成一次请求

```mermaid
flowchart TB
    I["网页 · 命令行 · 经典语音"] --> C["对话与上下文"]
    J["后台调度"] -->|模型任务| C
    J -->|固定提醒与动作| N["本地通知与设备服务"]
    C -->|本轮请求| M["选择日常或复杂模型"]
    M -->|回答或调用请求| C
    C -->|结构化调用| P["规划与权限复核"]
    P --> T["内置工具 · 只读 MCP"]
    T -->|执行回执| C
    C --> R["回答 · 附件 · 任务结果"]
    N --> R
```

- **选模型**　两路可以填不同的接口、模型名和密钥。只填一路也能用。启用自动切换后，明确欠费时每轮最多切换一次。[双模型设置](GUIDE.md#双模型设置)
- **做操作**　模型可以申请工具。热猫逐步检查权限、执行并核对结果。如果文件已经保存，后续汇总时又发生欠费，备用模型只能整理已有结果。[一次请求的完整过程](ARCHITECTURE.md#一次请求的完整过程)
- **查进度**　“设备”页分开显示前台对话和后台任务。音频由独立进程管理，声卡异常时仍可使用文字和任务。[音频故障排查](ARCHITECTURE.md#音频隔离与诊断)

## 快速开始

在 Linux ARM64 上准备 Git 和稳定版 Rust。下面以 Debian 或 Ubuntu 首次安装为例，使用普通用户启动服务。已经克隆仓库时，从项目根目录执行构建步骤。

```sh
sudo apt install git build-essential pkg-config libasound2-dev
git clone https://github.com/heiyt/HotCat.git
cd HotCat
cargo build --release --locked
mkdir -p ~/.local/opt/hotcat
cp target/release/hotcat vendor/voice-core/audio/campplus.onnx deploy/hotcat.service ~/.local/opt/hotcat/
cd ~/.local/opt/hotcat
./hotcat serve
```

另开终端运行 `~/.local/opt/hotcat/hotcat url`，在本机浏览器打开完整链接。**链接含管理令牌，请勿分享。** 开发板没有桌面时，使用 [SSH 转发](GUIDE.md#本机访问与-ssh-转发)。

确认能打开管理页后，可按需设置[开机自启](GUIDE.md#开机自启)。

## 选择对话方式

| 方式 | 在设置里填写 |
| --- | --- |
| [文字聊天](GUIDE.md#第一次使用) | 支持 OpenAI 兼容流式对话的接口地址、模型和密钥 |
| [经典语音](GUIDE.md#第一次使用) | 在文字聊天基础上，配置语音识别和语音合成。支持声纹区分主人与访客 |
| [纯豆包](GUIDE.md#纯豆包实时语音) | 配置豆包实时语音，所有说话人按访客处理 |

打开语音页，说 **“你好热猫”** 或点击 **“直接对话”**。关闭网页后设备麦克风仍会待命，可在设置中关闭。

唤醒检测在本机完成。聊天、记忆和任务保存在设备上。唤醒后的音频和对话内容会按配置发给相应服务商，可能产生费用。详见[权限和数据](GUIDE.md#权限和数据)。

---

[Apache-2.0](LICENSE) · 部分语音功能源自 [HotDog](https://github.com/heiyt/HotDog) · [模型来源与许可](vendor/voice-core/audio/SOURCES.txt)

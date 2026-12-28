use super::Lang;
use baiji_app::profiles::{Change, Error, Field, Filter};
macro_rules! labels {
    ($($name:ident: $en:literal, $zh:literal;)*) => {
        #[derive(Clone, Copy)]
        pub(crate) enum Word { $($name,)* }
        impl Lang {
            pub(crate) fn profile(self, word: Word) -> &'static str {
                let (en,zh) = match word { $(Word::$name => ($en,$zh),)* };
                if self == Self::Zh { zh } else { en }
            }
        }
    };
}
labels! {
    Title:"Models & providers","模型与供应商";
    Usage:"Use /models, /models add, /models show <profile> or /models use <profile> [model]","用法 /models、/models add、/models show <配置名> 或 /models use <配置名> [模型]";
    Live:"Running","当前运行";
    Profile:"Profile","配置";
    Default:"Default model","默认模型";
    Custom:"Custom gateway","自定义网关";
    Preset:"Preset","预设端点";
    Project:"This project overrides model settings at startup.","此项目有模型覆盖项，重启时将按项目设置加载。";
    NoModel:"No results. Press r to fetch models or m to enter an ID.","没有匹配项。按 r 获取模型列表或按 m 输入模型 ID。";
    Confirm:"y confirm   n / Esc cancel","y 确认   n / Esc 取消";
    Wait:"Checking…  Esc cancel","检测中…  Esc 取消";
    Saved:"Saved locally","已保存到本地";
    Activated:"Active for the next request","下一次请求使用新配置";
    Cancelled:"Local request cancelled","本地请求已取消";
    Browse:"Tab profile  ↑↓ model  / search  s filter  f favorite  Enter switch  m manual  r fetch  t test  n add  e edit  x remove  F5 reload  Esc back","Tab 配置  ↑↓ 模型  / 搜索  s 筛选  f 收藏  Enter 切换  m 手动  r 刷新  t 检测  n 新增  e 编辑  x 删除  F5 重读  Esc 返回";
    Input:"Enter accept  Ctrl+U clear  Esc cancel","Enter 确定  Ctrl+U 清空  Esc 取消";
    Wizard:"Enter next  ↑↓ choices  Shift+Tab previous  Ctrl+U clear  Esc cancel","Enter 下一项  ↑↓ 选择  Shift+Tab 上一步  Ctrl+U 清空  Esc 取消";
    Search:"Find model or owner","搜索模型或所属方";
    Manual:"Model ID","模型 ID";
    Context:"Context","上下文窗口";
    Output:"Max output","最大输出";
    Reported:"reported","接口返回";
    Estimated:"estimate","估算";
    Vision:"Image input","图片输入";
    Reasoning:"Reasoning","推理";
    Tools:"Tools","工具调用";
    Yes:"yes","支持";
    No:"no","不支持";
    Unknown:"unknown","未知";
    Auto:"auto","自动";
    Key:"Credential","密钥";
    Name:"Profile name","配置名称";
    Vendor:"Provider ID","供应商 ID";
    Endpoint:"Endpoint","端点";
    Gateway:"Base URL","网关地址";
    Protocol:"Protocol","协议";
    Image:"Vision model","视觉模型";
    KeyHint:"Enter a key or $NAME. Blank keeps a saved key only on the same route. A literal is stored as plain text.","输入密钥或 $变量名。仅原路由可留空沿用已有密钥。直接输入会以明文保存。";
    UrlHint:"HTTPS or local loopback HTTP. Blank keeps the current URL. Use - to reset to the preset.","HTTPS 或本机回环 HTTP。留空保留现有地址，输入 - 恢复厂商预设。";
    NameHint:"Use 1–48 bytes of letters, digits, _ or -.","1～48 字节，允许字母、数字、下划线或短横线。";
    Optional:"Optional. Leave blank to omit.","选填，留空表示不设置。";
    ModelHint:"A saved profile can start without a model. Fetch the catalog or enter an ID before switching.","新配置可暂不指定模型。切换前请获取列表或手动输入模型 ID。";
    History:"Switch globally. Future requests may send this conversation and its attachments to the selected provider.","切换全局配置。后续请求可能将本会话历史和附件发给所选供应商。";
    Parked:"Save without changing the active provider. No network request.","仅保存，不切换当前供应商，不发起网络请求。";
    List:"Fetch catalog","获取模型列表";
    Test:"Test inference","推理检测";
    FetchInfo:"Send this profile's credentials only to its models endpoint. No conversation data.","仅向该配置的模型列表接口发送凭证，不发送会话内容。";
    TestInfo:"Send only “Reply with OK.” with a 256-token output limit. May incur charges. No history or tools.","仅发送固定测试文本 Reply with OK.，输出上限 256 Token。可能计费，不携带历史或工具。";
    Success:"Connected","连接成功";
    Empty:"Empty catalog","列表为空";
    Create:"Save new profile","保存新配置";
    Edit:"Update profile","更新配置";
    Switch:"Switch model","切换模型";
    Star:"Add favorite","加入收藏";
    Unstar:"Remove favorite","取消收藏";
    Remove:"Remove this saved profile, credential and favorites","删除这套保存的配置、密钥引用与收藏";
    All:"All","全部";
    Favorites:"Favorites","收藏";
    Long:"Reported ≥128k","已确认 ≥128k";
    Ready:"configured","已配置";
    Missing:"missing","未配置";
    Owner:"Owner","所属方";
    ClearStars:"Changing the route clears this profile’s favorites.","变更供应商或路由将清空此配置的收藏。";
}
use Word::*;
impl Lang {
    pub(crate) fn profile_field(self, f: Field) -> &'static str {
        self.profile(match f {
            Field::Name => Name,
            Field::Vendor => Vendor,
            Field::Endpoint => Endpoint,
            Field::Gateway => Gateway,
            Field::Protocol => Protocol,
            Field::Key => Key,
            Field::Model => Default,
            Field::Vision => Image,
        })
    }
    pub(crate) fn profile_change(self, c: Change) -> &'static str {
        self.profile(match c {
            Change::Create => Create,
            Change::Edit => Edit,
            Change::Switch => Switch,
            Change::Favorite => Star,
            Change::Unfavorite => Unstar,
            Change::Remove => Remove,
        })
    }
    pub(crate) fn profile_filter(self, f: Filter) -> &'static str {
        self.profile(match f {
            Filter::All => All,
            Filter::Favorites => Favorites,
            Filter::Vision => Vision,
            Filter::Tools => Tools,
            Filter::Reasoning => Reasoning,
            Filter::Long => Long,
        })
    }
    pub(crate) fn profile_error(self, e: Error) -> &'static str {
        let (en, zh) = match e {
            Error::Read => ("Could not read settings", "无法读取配置文件"),
            Error::Invalid => ("Invalid profile data or input", "配置数据或输入无效"),
            Error::Unknown => ("Unknown profile", "未找到此配置"),
            Error::Duplicate => ("Profile name already exists", "配置名称已存在"),
            Error::Name => ("Invalid profile name", "配置名称无效"),
            Error::Vendor => ("Choose a provider ID", "请选择供应商 ID"),
            Error::Endpoint => (
                "Invalid endpoint for this provider",
                "所选供应商不支持此端点",
            ),
            Error::Gateway => (
                "Check the gateway. No userinfo, query or fragment.",
                "请检查网关。不可包含用户信息、查询参数或片段。",
            ),
            Error::Protocol => (
                "Choose chat, responses, anthropic or auto",
                "请选择 chat、responses、anthropic 或 auto",
            ),
            Error::Key => (
                "Enter a usable key or existing variable for this route",
                "请为此路由输入可用密钥或已有环境变量",
            ),
            Error::Model => (
                "Select a model or press m to enter an ID",
                "请选择模型或按 m 手动输入模型 ID",
            ),
            Error::Busy => (
                "Wait for the active task or save to finish",
                "请等待当前任务或保存操作完成",
            ),
            Error::Conflict => (
                "Settings changed. Reload with F5 or restart after a route change.",
                "配置已变更。按 F5 重读，路由已变更时请重启。",
            ),
            Error::Write => ("Could not save profile", "保存配置失败"),
            Error::Active => (
                "Switch to another profile before removing this one",
                "请切换到其他配置后再删除此项",
            ),
            Error::Unsupported => (
                "Catalog unavailable. Press m to enter a model.",
                "此端点不提供模型目录。按 m 手动输入。",
            ),
            Error::Limit => (
                "Profile, favorite or input limit reached",
                "达到配置、收藏或输入长度上限",
            ),
        };
        if self == Self::Zh { zh } else { en }
    }
}

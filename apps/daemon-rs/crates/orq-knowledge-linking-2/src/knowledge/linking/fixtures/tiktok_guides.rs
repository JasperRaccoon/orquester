//! Port of apps/daemon/src/knowledge/linking/fixtures/tiktok-guides.ts
//!
//! Two entries shaped like a live pair the pair checks judged on cut text (2026-10-27): a short 13-step guide that says "make an outlook/proton email",
//! and a long guide (about 15,000 characters) whose "use Gmail, other providers carry a higher risk" passage sits far past its opening. Wording is
//! shortened and rephrased from the saved entries; the shape (numbered steps, one paragraph per line, the key passage deep inside) is theirs.
use orq_api_5::api_pkg::KnowledgeConceptRef;
use std::sync::LazyLock;

/// A fixture entry; `author` and `concepts` only where the TS fixture has them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GuideFixture {
    pub id: &'static str,
    pub title: &'static str,
    pub author: Option<&'static str>,
    pub body: String,
    pub concepts: Vec<KnowledgeConceptRef>,
}

fn concept(id: &str, r#type: &str, name: &str) -> KnowledgeConceptRef {
    KnowledgeConceptRef { id: id.into(), name: name.into(), r#type: r#type.into() }
}

fn filler(topic: &str, n: usize) -> Vec<String> {
    (1..=n)
        .map(|part| {
            format!(
                "{topic}, part {part}: take your time here and write down what you changed. Every device in the farm should go through the same routine, in the same order, so a mistake on one phone is easy to trace back later and does not spread to the others you manage."
            )
        })
        .collect()
}

fn line(text: &str) -> Vec<String> {
    vec![text.to_owned()]
}

pub static SHORT_GUIDE: LazyLock<GuideFixture> = LazyLock::new(|| GuideFixture {
    id: "ke_bk4lk3nknmiw",
    title: "Make any phone hit a US audience on TikTok: 13 steps (used iPhone, ISP proxy, Shadowrocket)",
    body: [
        "heres how to make any phone hit a US audience on tiktok. step by step",
        "1) buy a used iphone 12 (~$50), factory reset it and take the sim out",
        "2) on the setup screens set the language to english and the country to United States, then connect to wifi",
        "3) create a US apple id and verify it with a US number from grizzly sms",
        "4) turn off mobile data and bluetooth, then Location Services off and Find My iPhone off",
        r#"5) Settings → General → Date & Time → disable "Set Automatically" → set to the US city your proxy is in"#,
        "6) open the weather app, it should now show US weather",
        "7) download shadowrocket from the app store (you need a US itunes gift card since the account is US)",
        r#"8) buy an isp proxy at iproyal, pick the "ip quality" option for a low fraud score, then set the protocol to socks5"#,
        "9) add it in shadowrocket: set the type to socks5, then enter the address, port, user and password and save",
        "10) check the proxy at ipqualityscore.com and scamalytics.com, both have to read low risk",
        "11) make an outlook/proton email and use it to create the tiktok account",
        "12) open the app, if you see a US shop and a US for you page its all set up right",
        "13) then warm it up for 48 hours before you post, just scroll a few times a day and engage with US content",
    ]
    .join("\n\n"),
    ..Default::default()
});

pub static SHORT_GUIDE_CONCEPTS: LazyLock<Vec<KnowledgeConceptRef>> = LazyLock::new(|| {
    vec![
        concept("tactic-outlook-proton-email", "Tactic", "Outlook/Proton email for TikTok account"),
        concept("tool-shadowrocket", "Tool", "Shadowrocket"),
        concept("tactic-isp-proxy-socks5", "Tactic", "ISP proxy with socks5"),
        concept("tactic-48h-warm-up", "Tactic", "Warm up the account for 48 hours before posting"),
    ]
});

/// The sentence the check must see in [`LONG_GUIDE`].
pub const GMAIL_PASSAGE: &str = "Use Gmail specifically, other email providers (Outlook, Yahoo, ProtonMail, etc.) carry a significantly higher risk of your TikTok account getting flagged or banned. Gmail is the safest and most widely accepted option.";

pub static LONG_GUIDE: LazyLock<GuideFixture> = LazyLock::new(|| GuideFixture {
    id: "ke_mq74jvvzggnn",
    title: "Step-by-step iPhone setup for TikTok to target US (or any country) users + account warm-up",
    body: [
        line("Step-by-step phone setup for TikTok to target US (or any country) users and proper account warm-up."),
        line("This is why I target US users instead of local users: users in my country have an extremely low payment conversion rate from apps, while the US and other developed countries have a much higher rate. This playbook is free and not sponsored by anyone."),
        line("Step 1: Factory Reset the iPhone"),
        line("Before setting up any iPhone for use in a TikTok farm, you need to ensure the device is in a completely clean state. A factory reset wipes all previous data, accounts, settings and cached location info."),
        filler("Resetting", 8),
        line("Step 2: Set Language and Region"),
        line("On the Hello screen, select the language of your target country and the matching region. These settings must align with your VPN/proxy IP, SIM card, and the time zone you will set in later steps."),
        filler("Region settings", 8),
        line("Step 3: Create a New iCloud Account"),
        line("First, create a fresh email"),
        line("Go to mail.google.com and create a brand new Gmail account."),
        line(GMAIL_PASSAGE),
        line("Don't reuse any personal information from your real accounts. Use a fresh name."),
        line("Then create the Apple ID with the fresh Gmail you just created as the Apple ID email."),
        filler("Apple ID", 6),
        line("Step 4: Set App Store Region to Target Country"),
        line("The App Store region is a separate setting tied to your Apple ID. Make sure it matches your target country so you download the correct regional version of TikTok."),
        filler("App Store region", 6),
        line("Step 5: Install and Configure VPN/Proxy"),
        line("Use a paid service with a dedicated/static IP. Free VPNs use shared IP pools that get flagged and blacklisted fast."),
        filler("Proxy setup", 8),
        line("Step 6: Create TikTok Accounts"),
        line("Sign up using the same fresh Gmail you created in Step 3 for your first account. Start with just 1–2 accounts."),
        filler("Account creation", 6),
        line("Final Notes"),
        line("Keep your VPN active at all times. Never open TikTok without your VPN or proxy connected."),
        filler("Daily routine", 6),
    ]
    .concat()
    .join("\n"),
    ..Default::default()
});

pub static LONG_GUIDE_CONCEPTS: LazyLock<Vec<KnowledgeConceptRef>> = LazyLock::new(|| {
    vec![
        concept("tactic-fresh-gmail", "Tactic", "Create TikTok accounts with a fresh Gmail"),
        concept("tactic-static-ip", "Tactic", "Install and configure a paid dedicated/static IP VPN/proxy"),
        concept("tactic-48h-warm-up", "Tactic", "Warm up the account for 48 hours before posting"),
    ]
});

/// Three saved posts shaped like a live conflict the pair checks never reached (2026-10-27): a 7-step guide that says "install a VPN (I use NordVPN…)", a
/// post that says "do not use NordVPN… you get shadow banned" and to self-host a VPN instead, and a post that says TikTok detects VPNs and even ISP
/// proxies. Shortened from the saved entries; their concepts are the live ones.
pub static NORDVPN_GUIDE: LazyLock<GuideFixture> = LazyLock::new(|| GuideFixture {
    id: "ke_cqdqkean26qc",
    title: "How to create a US TikTok account and target only the US (7 steps)",
    author: Some("Emanuele Totaro"),
    body: [
        "Ok, so after several of my videos went viral on different TikTok accounts, many of you asked how I create a US account and target only the US.",
        "1. Buy a second phone (preferably an iPhone, as it's harder to track)",
        "2. Fully reset it to factory settings",
        "3. Set the language and region to United States",
        "4. Create a US iCloud account using a virtual number via TextMe",
        "5. Before downloading TikTok, install a VPN (I use NordVPN, connect to Los Angeles or San Francisco)",
        "6. Download TikTok, create an account, and always connect with the VPN from now on",
        "7. Warm up your account for 5-7 days and you're done",
    ]
    .join("\n\n"),
    concepts: vec![
        concept("channel-tiktok", "Channel", "TikTok"),
        concept("tool-nordvpn", "Tool", "NordVPN"),
        concept("tool-vpn", "Tool", "VPN"),
        concept("tool-iphone", "Tool", "iPhone"),
        concept("tactic-install-vpn", "Tactic", "Install a VPN before downloading TikTok"),
    ],
});

pub static NORDVPN_WARNING: LazyLock<GuideFixture> = LazyLock::new(|| GuideFixture {
    id: "ke_njlwow7jldha",
    title: "Don't use NordVPN for US TikTok — self-host Outline VPN on Hetzner ($5/mo)",
    author: Some("daniel"),
    body: [
        "do not use NordVPN for tiktok to target US Audience.",
        "you get shadow banned instantly.",
        "most people using cheap VPNs or residential proxies get flagged by tiktok because hundreds of others share the same ip.",
        "solution: host your own VPN on hetzner using Outline VPN for $5/month and takes 10 minutes.",
        "rotate ip monthly by redeploying your server",
        "this makes tiktok think your connection is a normal us home user, not a clipper using shared vpn/proxy.",
    ]
    .join("\n\n"),
    concepts: vec![
        concept("channel-tiktok", "Channel", "TikTok"),
        concept("tool-nordvpn", "Tool", "NordVPN"),
        concept("tool-outline-vpn", "Tool", "Outline VPN"),
        concept("tool-residential-proxies", "Tool", "Residential proxies"),
        concept("tactic-no-nordvpn", "Tactic", "Don't use NordVPN or shared VPNs/residential proxies for US TikTok"),
    ],
});

pub static VPN_DETECTION: LazyLock<GuideFixture> = LazyLock::new(|| GuideFixture {
    id: "ke_5trfwm5kbe2a",
    title: "TikTok detects VPNs and proxies on the device (Use-Vpn and Is-Mockip flags), even residential/mobile/ISP ones",
    author: Some("yanme"),
    body: [
        "fyi, tiktok knows you're using a vpn (yes, even if you use a residential or mobile or isp proxy). the app has:",
        r#"- a flag "Use-Vpn" that checks for tunnel-like names containing tun, tap, ipsec, ppp, etc."#,
        r#"- a flag "Is-Mockip" checks the proxy configuration returned for a reference url"#,
        "a proxy that is transparent & upstream (eg. on your router) would be invisible to these checks, but i don't bother with that",
    ]
    .join("\n"),
    concepts: vec![
        concept("channel-tiktok", "Channel", "TikTok"),
        concept("tool-vpn", "Tool", "VPN"),
        concept("tool-isp-proxy", "Tool", "ISP proxy"),
        concept("tactic-device-detection", "Tactic", "On-device VPN and proxy detection"),
    ],
});

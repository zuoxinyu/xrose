//! Resolve the same portable edges for disclosure, review and commit.
use super::*;
use crate::model::{MAX_CHAIN_HOPS, Protocol};

const MAX_ITEMS: usize = 10_000;

fn label(value: &str) -> String {
    let text = crate::mcp::sanitize::sanitize_untrusted(value, 128);
    if text.is_empty() || text.contains("://") || text.contains("enc:v1:") {
        return "—".into();
    }
    text
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 256
        && !value.contains(['/', '\\'])
        && crate::mcp::sanitize::sanitize_untrusted(value, 256) == value
}

// The length prefix keeps the pair unambiguous even for IDs containing colons.
fn child_key(group: &RouteRuleGroup, rule: &RouteRule) -> String {
    format!("child:{}:{}:{}", group.id.len(), group.id, rule.id)
}

pub(super) fn portable_node(node: &Node) -> bool {
    let c = &node.credentials;
    let has_private_key = |certs: &crate::model::VpnCertificates| {
        !certs.private_key_pem.is_empty() || !certs.private_key_password.is_empty()
    };
    node.id != crate::model::DIRECT_VIRTUAL_NODE_ID
        && !node.id.starts_with("mesh-exit-")
        && !node.tags.iter().any(|tag| tag == "mesh-exit")
        && !c
            .ssh
            .as_ref()
            .is_some_and(|v| v.private_key.is_some() || v.private_key_passphrase.is_some())
        && !c
            .wireguard
            .as_ref()
            .is_some_and(|v| !v.private_key.is_empty())
        && !c
            .openvpn
            .as_ref()
            .is_some_and(|v| has_private_key(&v.certificates) || !v.control_key.is_empty())
        && !c
            .openconnect
            .as_ref()
            .is_some_and(|v| has_private_key(&v.certificates))
}

pub(super) fn rule_tags(rule: &RouteRule) -> impl Iterator<Item = String> + '_ {
    let m = &rule.matchers;
    m.rule_sets
        .iter()
        .cloned()
        .chain(m.geosites.iter().map(|tag| format!("geosite-{tag}")))
        .chain(m.geoips.iter().map(|tag| format!("geoip-{tag}")))
}

impl Item {
    pub(super) fn rules(&self) -> &[RouteRule] {
        match self {
            Self::Group(g) => &g.rules,
            Self::Rule(r) => std::slice::from_ref(r),
            _ => &[],
        }
    }

    pub(super) fn group_ids(&self) -> impl Iterator<Item = &str> {
        let hops = match self {
            Self::Node(n) => n.chain_hops.as_slice(),
            _ => &[],
        };
        self.rules()
            .iter()
            .filter_map(|r| r.action.group.as_deref())
            .chain(hops.iter().filter_map(|h| match h {
                ChainHop::Group(id) => Some(id.as_str()),
                _ => None,
            }))
    }

    fn sensitive(&self) -> bool {
        match self {
            // Unknown protocol extensions, paths and request headers are not a
            // basis for a standing grant, even on an otherwise anonymous proxy.
            Self::Node(n) => {
                !matches!(
                    n.protocol,
                    Protocol::Socks | Protocol::Http | Protocol::Chain
                ) || n.credentials != Default::default()
                    || n.tls != Default::default()
                    || n.transport != Default::default()
                    || n.server.contains(['@', '/', '?', '#'])
            }
            Self::Network(_) | Self::Subscription(_) => true,
            // An arbitrary URL can carry credentials in its path, not just its query.
            Self::Set(s) => {
                crate::adapters::default_rule_set(&s.tag).is_none_or(|default| default.url != s.url)
            }
            Self::Rule(_) | Self::Group(_) => self
                .rules()
                .iter()
                .any(|r| !r.matchers.process_paths.is_empty()),
        }
    }
}

pub(super) struct Index<'a> {
    bundle: &'a Bundle,
    entries: BTreeMap<String, &'a Item>,
}

impl<'a> Index<'a> {
    pub(super) fn new(bundle: &'a Bundle) -> Self {
        Self {
            bundle,
            entries: bundle.items.iter().map(|i| (i.key(), i)).collect(),
        }
    }

    // There are only two portable edges: rule -> set and chain -> concrete
    // node. Neither target may itself have dependencies. Group membership
    // stays local and is never followed when building a portable selection.
    pub(super) fn describe(&self, item: &Item) -> ShareRow {
        let mut references = Vec::new();
        let mut dependencies = Vec::new();
        let mut seen = BTreeSet::new();
        if let Item::Group(g) = item {
            references.extend(g.rules.iter().map(|r| label(&r.name)));
        }
        for tag in item.rules().iter().flat_map(rule_tags) {
            let key = format!("set:{tag}");
            if !seen.insert(key.clone()) {
                continue;
            }
            if self.entries.contains_key(&key) || crate::adapters::default_rule_set(&tag).is_none()
            {
                dependencies.push(key);
            } else {
                references.push(label(&tag));
            }
        }
        if let Item::Node(n) = item {
            for hop in &n.chain_hops {
                if let ChainHop::Node(id) = hop {
                    dependencies.push(format!("node:{id}"));
                }
            }
        }
        let mut sensitive = item.sensitive()
            || dependencies.iter().any(|key| {
                self.entries
                    .get(key)
                    .is_none_or(|target| target.sensitive())
            });
        for id in item.group_ids() {
            if seen.insert(format!("outbound:{id}")) {
                if let Some(name) = self.bundle.outbound_names.get(id) {
                    references.push(label(name));
                } else {
                    sensitive = true;
                }
            }
        }
        ShareRow {
            key: item.key(),
            category: item.parts().0,
            name: label(item.parts().3),
            sensitive,
            dependencies,
            references,
        }
    }
}

impl Bundle {
    pub fn catalog(&self) -> Vec<ShareRow> {
        let index = Index::new(self);
        let mut rows = Vec::new();
        for item in &self.items {
            rows.push(index.describe(item));
            if let Item::Group(group) = item {
                for rule in &group.rules {
                    let mut row = index.describe(&Item::Rule(rule.clone()));
                    row.key = child_key(group, rule);
                    row.name = format!("{} › {}", label(&group.name), row.name);
                    rows.push(row);
                }
            }
        }
        rows
    }

    pub fn selected(&self, keys: &BTreeSet<String>) -> Result<Self> {
        if keys.is_empty() {
            return Err(Error::config("请选择当前列表中的共享项目"));
        }
        let index = Index::new(self);
        let mut matched = BTreeSet::new();
        let mut dependencies = BTreeSet::new();
        let mut items = Vec::new();
        for item in &self.items {
            let key = item.key();
            let whole = keys.contains(&key);
            if whole {
                matched.insert(key);
                dependencies.extend(index.describe(item).dependencies);
                items.push(item.clone());
            }
            if let Item::Group(group) = item {
                for rule in &group.rules {
                    let key = child_key(group, rule);
                    if !keys.contains(&key) {
                        continue;
                    }
                    if !matched.insert(key) {
                        return Err(Error::config("共享配置中存在重复的分组规则"));
                    }
                    if !whole {
                        let mut detached = rule.clone();
                        detached.enabled &= group.enabled;
                        detached.preset_managed = Some(false);
                        let single = Item::Rule(detached);
                        dependencies.extend(index.describe(&single).dependencies);
                        items.push(single);
                    }
                }
            }
        }
        if &matched != keys {
            return Err(Error::config("共享项目已变化或无法移植，请重新选择"));
        }
        // Keep an explicit and an automatic selection byte-for-byte equivalent.
        items.retain(|i| !dependencies.contains(&i.key()));
        items.extend(
            self.items
                .iter()
                .filter(|i| dependencies.contains(&i.key()))
                .cloned(),
        );
        let mut outbound_names = BTreeMap::new();
        for id in items.iter().flat_map(Item::group_ids) {
            let name = self
                .outbound_names
                .get(id)
                .ok_or_else(|| Error::config("所选项目引用的出站组不存在或未启用"))?;
            outbound_names.insert(id.to_owned(), name.clone());
        }
        let included_subs: BTreeSet<_> = items
            .iter()
            .filter_map(|i| match i {
                Item::Subscription(s) => Some(s.id.clone()),
                _ => None,
            })
            .collect();
        for item in &mut items {
            if let Item::Node(n) = item
                && n.subscription_id
                    .as_ref()
                    .is_some_and(|id| !included_subs.contains(id))
            {
                n.subscription_id = None;
                n.source = NodeSource::Import;
            }
        }
        let selected = Self {
            items,
            outbound_names,
            baseline: String::new(),
        };
        selected.validate()?;
        Ok(selected)
    }

    pub(crate) fn is_sensitive(&self) -> bool {
        self.items.iter().any(Item::sensitive) || self.validate().is_err()
    }

    pub(crate) fn validate_legacy(&self) -> Result<()> {
        self.validate()?;
        let index = Index::new(self);
        if self.items.iter().any(|i| {
            matches!(i, Item::Set(_))
                || matches!(i, Item::Node(n) if n.is_chain())
                || !index.describe(i).dependencies.is_empty()
        }) {
            return Err(Error::config(
                "临时共享码不支持代理链或依赖规则集的规则，请改用已配对设备共享",
            ));
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        let mut count = self.items.len() + self.outbound_names.len();
        for item in &self.items {
            if let Item::Group(group) = item {
                count += group.rules.len();
            }
        }
        if count > MAX_ITEMS || self.items.is_empty() {
            return Err(Error::config(
                "请选择包含数据的类别，每次最多同步一万项（含分组子项和依赖）",
            ));
        }
        if serde_json::to_vec(self)?.len() > super::super::MAX_DATA {
            return Err(Error::config("共享数据超过 8 MiB，请减少所选项目"));
        }
        let index = Index::new(self);
        let mut group_ids = BTreeSet::new();
        let mut rule_ids = BTreeSet::new();
        let mut set_tags = BTreeSet::new();
        let mut sub_urls = BTreeSet::new();
        let mut implicit = BTreeSet::new();
        for item in &self.items {
            if !valid_id(item.parts().2) || index.entries.len() != self.items.len() {
                return Err(Error::config("共享配置包含无效或重复的标识"));
            }
            match item {
                Item::Network(p) => {
                    // A legacy peer may still send an SSH preference; never apply it.
                    let mut permitted = portable_mesh(p);
                    permitted.tailscale.ssh_server = p.tailscale.ssh_server.clone();
                    if &permitted != p {
                        return Err(Error::config(
                            "组网配置包含禁止共享的设备选项，请在对端重新选择",
                        ));
                    }
                    portable_mesh(p)
                        .validate()
                        .map_err(|_| Error::config("共享的组网配置无效，请在对端检查设置"))?;
                }
                Item::Node(n) => index.validate_node(n)?,
                Item::Subscription(s) => {
                    if !web_url(&s.url, true) || !sub_urls.insert(&s.url) || portable_sub(s) != *s {
                        return Err(Error::config(
                            "节点订阅须使用唯一的 HTTP(S) 地址且不包含本机更新记录",
                        ));
                    }
                }
                Item::Set(set) => {
                    if !crate::route::transfer::safe_tag(&set.tag)
                        || !set_tags.insert(set.tag.to_lowercase())
                        || (!set.id.is_empty() && !valid_id(&set.id))
                        || !web_url(&set.url, false)
                    {
                        return Err(Error::config(
                            "请使用唯一的规则集标签，来源须为不含认证信息、查询参数或片段的 HTTP(S) 地址",
                        ));
                    }
                }
                _ => {}
            }
            for id in item.group_ids() {
                if !valid_id(id)
                    || self
                        .outbound_names
                        .get(id)
                        .is_none_or(|name| name.trim().is_empty() || name.len() > 512)
                {
                    return Err(Error::config("共享配置缺少有效的出站组引用，请重新选择"));
                }
                group_ids.insert(id);
            }
            for rule in item.rules() {
                if !valid_id(&rule.id) || !rule_ids.insert(&rule.id) {
                    return Err(Error::config("共享配置包含无效或重复的规则标识"));
                }
                for tag in rule_tags(rule) {
                    if !crate::route::transfer::safe_tag(&tag) {
                        return Err(Error::config("规则集标签无效，请移除路径字符"));
                    }
                    if !index.entries.contains_key(&format!("set:{tag}")) {
                        if crate::adapters::default_rule_set(&tag).is_none() {
                            return Err(Error::config("请补齐规则引用的自定义规则集"));
                        }
                        implicit.insert(tag);
                    }
                }
            }
        }
        if group_ids.len() != self.outbound_names.len() || count + implicit.len() > MAX_ITEMS {
            return Err(Error::config("共享配置引用多余或超出一万项，请重新选择"));
        }
        Ok(())
    }
}

fn web_url(value: &str, subscription: bool) -> bool {
    url::Url::parse(value).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.has_host()
            && (subscription
                || (u.username().is_empty()
                    && u.password().is_none()
                    && u.query().is_none()
                    && u.fragment().is_none()))
    })
}

impl Index<'_> {
    fn validate_node(&self, n: &Node) -> Result<()> {
        if !portable_node(n) || n.subscription_id.as_deref().is_some_and(|id| !valid_id(id)) {
            return Err(Error::config(
                "共享配置包含不可移植的节点或私钥，请移除后重试",
            ));
        }
        if !n.is_chain() {
            if n.server.trim().is_empty() || n.port == 0 || !n.chain_hops.is_empty() {
                return Err(Error::config("共享配置包含无效节点，请检查地址和端口"));
            }
            return Ok(());
        }
        if n.name.trim().is_empty()
            || !(2..=MAX_CHAIN_HOPS).contains(&n.chain_hops.len())
            || !n.server.is_empty()
            || n.port != 0
            || n.credentials != Default::default()
            || n.tls != Default::default()
            || n.transport != Default::default()
        {
            return Err(Error::config("代理链配置无效，请检查名称和跳点"));
        }
        let mut seen = BTreeSet::new();
        for (i, hop) in n.chain_hops.iter().enumerate() {
            match hop {
                ChainHop::Group(_) if i == 0 => {}
                ChainHop::Node(id)
                    if seen.insert(id)
                        && matches!(self.entries.get(&format!("node:{id}")), Some(Item::Node(target)) if !target.is_chain()) =>
                    {}
                _ => {
                    return Err(Error::config(
                        "代理链跳点缺失、重复或嵌套，仅首跳可使用出站组",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GroupKind, Matchers, OutboundGroup, RouteAction, RuleSetSource};

    fn capture(model: &AppModel) -> Bundle {
        Bundle::capture(model, &[], &[], &Category::ALL.into())
    }

    fn merge(bundle: &Bundle, model: &mut AppModel, keys: &[&str]) -> Result<()> {
        let keys = keys.iter().map(|s| s.to_string()).collect();
        bundle.merge(
            &keys,
            model,
            &mut Vec::new(),
            &mut Vec::new(),
            &BTreeSet::new(),
        )
    }

    fn custom() -> RuleSet {
        RuleSet {
            id: "fixture-definition".into(),
            tag: "fixture".into(),
            url: "https://rules.example.test/fixture.srs".into(),
            format: Default::default(),
            download_detour: false,
            update_interval_hours: 48,
        }
    }

    fn rule_using(tag: &str) -> RouteRule {
        let mut rule = RouteRule::new(
            "Chosen",
            Matchers {
                rule_sets: vec![tag.to_owned(), tag.to_owned()],
                ..Default::default()
            },
            RouteAction::direct(),
        );
        rule.id = "chosen".into();
        rule
    }

    #[test]
    fn private_baseline_changes_expire_review_without_entering_wire_data() {
        let mut model = AppModel::default();
        model.nodes.push(proxy("first", 1080));
        let first = Bundle::local(&model, &[], &[]);
        model.updated_at += 1;
        assert!(first == Bundle::local(&model, &[], &[]));
        model.groups[0].members.push("first".into());
        let next = Bundle::local(&model, &[], &[]);
        assert!(first != next);
        assert_eq!(
            serde_json::to_vec(&first).unwrap(),
            serde_json::to_vec(&next).unwrap()
        );
        assert!(
            !serde_json::to_string(&first)
                .unwrap()
                .contains(&first.baseline)
        );
    }

    #[test]
    fn group_child_is_detached_with_only_its_own_dependencies() {
        let mut model = AppModel::default();
        model.routing.rule_sets.push(custom());
        let mut group = RouteRuleGroup {
            id: "g:1".into(),
            name: "Collection".into(),
            enabled: false,
            rules: vec![
                rule_using("fixture"),
                RouteRule::new(
                    "Not selected",
                    Matchers::default(),
                    RouteAction::proxy_via("proxy"),
                ),
            ],
        };
        let chosen = child_key(&group, &group.rules[0]);
        let plain = child_key(&group, &group.rules[1]);
        model.routing.rule_groups.push(group.clone());
        let draft = capture(&model);
        let rows = draft.catalog();
        let row = rows.iter().find(|row| row.key == chosen).unwrap();
        assert_eq!(row.dependencies, ["set:fixture"]);
        assert!(row.references.is_empty() && row.sensitive);
        let selected = draft.selected(&[chosen.clone()].into()).unwrap();
        assert!(
            selected
                == draft
                    .selected(&[chosen.clone(), "set:fixture".into()].into())
                    .unwrap()
        );
        assert_eq!(selected.items.len(), 2);
        assert!(selected.outbound_names.is_empty());
        assert!(selected.is_sensitive() && selected.validate_legacy().is_err());
        assert!(
            !serde_json::to_string(&selected)
                .unwrap()
                .contains("Not selected")
        );
        assert!(matches!(&selected.items[0], Item::Rule(r) if !r.enabled && r.id == "chosen"));
        let preview = selected.review(&Bundle::local(&AppModel::default(), &[], &[]));
        assert_eq!(preview[0].dependencies, row.dependencies);
        assert!(preview[0].sensitive);
        let detached = draft.selected(&[plain].into()).unwrap();
        assert!(!detached.is_sensitive());
        detached.validate_legacy().unwrap();
        let whole = draft
            .selected(&["group:g:1".into(), chosen.clone()].into())
            .unwrap();
        assert!(matches!(&whole.items[..], [Item::Group(g), Item::Set(_)] if g == &group));
        group.rules[1].name = "Unrelated edit".into();
        model.routing.rule_groups[0] = group;
        assert!(selected == capture(&model).selected(&[chosen].into()).unwrap());
    }

    #[test]
    fn receive_requires_the_approved_definition_or_an_equivalent_local_one() {
        let mut remote = AppModel::default();
        remote.routing.rules.push(rule_using("fixture"));
        let keys = ["rule:chosen".into()].into();
        assert!(capture(&remote).selected(&keys).is_err());
        remote.routing.rule_sets.push(custom());
        let selected = capture(&remote).selected(&keys).unwrap();
        let mut broken = selected.clone();
        broken.items.pop();
        assert!(broken.validate().is_err());
        let mut local = AppModel::default();
        assert!(merge(&selected, &mut local, &["rule:chosen"]).is_err());
        let mut set = custom();
        set.id = "local-id".into();
        local.routing.rule_sets.push(set);
        merge(&selected, &mut local, &["rule:chosen"]).unwrap();
        local
            .routing
            .rule_sets
            .last_mut()
            .unwrap()
            .update_interval_hours += 1;
        let original = local.clone();
        assert!(merge(&selected, &mut local, &["rule:chosen"]).is_err());
        assert!(local == original);
        merge(&selected, &mut local, &["rule:chosen", "set:fixture"]).unwrap();
        let saved = local.routing.rule_sets.last().unwrap();
        assert_eq!(saved.id, "local-id");
        assert!(same_set(saved, &custom()));
    }

    #[test]
    fn builtin_resolution_must_agree_and_custom_mirrors_are_explicit() {
        let mut model = AppModel::default();
        model.routing.rules.push(rule_using("geoip-demo"));
        let keys = ["rule:chosen".into()].into();
        let selected = capture(&model).selected(&keys).unwrap();
        assert_eq!(selected.items.len(), 1);
        assert_eq!(selected.catalog()[0].references, ["geoip-demo"]);
        selected.validate_legacy().unwrap();
        let mut builtin_rule = RouteRule::new(
            "Builtin geo",
            Matchers {
                geosites: vec!["cn".into()],
                geoips: vec!["private".into()],
                ..Default::default()
            },
            RouteAction::direct(),
        );
        builtin_rule.id = "builtin".into();
        let mut builtin_model = AppModel::default();
        builtin_model.routing.rules.push(builtin_rule);
        capture(&builtin_model)
            .selected(&["rule:builtin".into()].into())
            .unwrap()
            .validate_legacy()
            .unwrap();
        let mut local = AppModel::default();
        local.routing.rule_set_source = RuleSetSource::JsDelivr;
        let original = local.clone();
        assert!(merge(&selected, &mut local, &["rule:chosen"]).is_err());
        assert!(local == original);
        model.routing.rule_set_source = RuleSetSource::JsDelivr;
        let mirrored = capture(&model).selected(&keys).unwrap();
        assert_eq!(mirrored.catalog()[0].dependencies, ["set:geoip-demo"]);
        assert!(mirrored.validate_legacy().is_err());
    }

    fn proxy(id: &str, port: u16) -> Node {
        let mut n = Node::new(id, Protocol::Socks, "proxy.example.test", port);
        n.id = id.into();
        n
    }

    fn chain(hops: Vec<ChainHop>) -> Node {
        let mut node = Node::new_chain("Route", hops);
        node.id = "path".into();
        node
    }

    fn hop(id: &str) -> ChainHop {
        ChainHop::Node(id.into())
    }

    #[test]
    fn chain_order_credentials_and_receiver_node_aliases_are_checked_together() {
        let mut remote = AppModel::default();
        let mut entry = proxy("first", 1081);
        entry.credentials.password = Some("fixture-field".into());
        let exit = proxy("last", 1082);
        remote.nodes = vec![exit, entry.clone(), chain(vec![hop("first"), hop("last")])];
        let draft = capture(&remote);
        let row = draft
            .catalog()
            .into_iter()
            .find(|r| r.key == "node:path")
            .unwrap();
        assert_eq!(row.dependencies, ["node:first", "node:last"]);
        assert!(row.sensitive);
        let selected = draft.selected(&[row.key].into()).unwrap();
        assert!(selected.is_sensitive());
        assert!(selected.validate_legacy().is_err());
        let mut local = AppModel::default();
        assert!(merge(&selected, &mut local, &["node:path", "node:last"]).is_err());
        entry.id = "local-entry".into();
        local.add_nodes([entry]);
        merge(&selected, &mut local, &["node:path", "node:last"]).unwrap();
        assert_eq!(
            local.node("path").unwrap().chain_hops,
            [hop("local-entry"), hop("last")]
        );
        assert_eq!(local.nodes.len(), 3);
        let preview = selected.review(&Bundle::local(&local, &[], &[]));
        assert!(
            preview
                .iter()
                .all(|r| r.difference == Difference::Identical)
        );
        assert!(
            !serde_json::to_string(&preview)
                .unwrap()
                .contains("fixture-field")
        );
    }

    #[test]
    fn group_hop_is_a_reference_only_and_must_resolve_uniquely_without_cycles() {
        let mut remote = AppModel::default();
        let mut group = OutboundGroup::new("Entrance", GroupKind::Selector);
        group.id = "remote".into();
        group.members = vec!["omitted".into()];
        remote.groups.push(group.clone());
        remote.nodes = vec![
            proxy("omitted", 1080),
            proxy("exit", 1081),
            chain(vec![ChainHop::Group(group.id.clone()), hop("exit")]),
        ];
        let selected = capture(&remote)
            .selected(&["node:path".into()].into())
            .unwrap();
        assert_eq!(selected.items.len(), 2);
        assert_eq!(selected.catalog()[0].references, ["Entrance"]);
        assert!(
            !serde_json::to_string(&selected)
                .unwrap()
                .contains("omitted")
        );
        let mut local = AppModel::default();
        let keys = ["node:exit", "node:path"];
        assert!(merge(&selected, &mut local, &keys).is_err());
        group.id = "local".into();
        local.nodes.push(proxy("omitted", 1080));
        local.groups.push(group.clone());
        local
            .groups
            .push(OutboundGroup::new("Entrance", GroupKind::Selector));
        assert!(merge(&selected, &mut local, &keys).is_err());
        local.groups.pop();
        local
            .group_mut("local")
            .unwrap()
            .members
            .push("path".into());
        let before = local.clone();
        assert!(merge(&selected, &mut local, &keys).is_err());
        assert!(before == local);
        local.group_mut("local").unwrap().members.pop();
        merge(&selected, &mut local, &keys).unwrap();
        assert_eq!(
            local.node("path").unwrap().chain_hops,
            [ChainHop::Group("local".into()), hop("exit")]
        );
    }

    #[test]
    fn reject_missing_duplicate_nested_gateway_and_private_key_hops() {
        let mut model = AppModel::default();
        let mut private = proxy("private", 1082);
        private.credentials.ssh = Some(crate::model::SshOptions {
            private_key: Some("fixture-field".into()),
            ..Default::default()
        });
        let mut nested = chain(vec![hop("first"), hop("last")]);
        nested.id = "nested".into();
        model.nodes = vec![
            proxy("first", 1080),
            proxy("last", 1081),
            private,
            nested,
            proxy("mesh-exit-fixture", 1083),
        ];
        let keys = ["node:path".into()].into();
        for id in [
            "missing",
            "last",
            "nested",
            "path",
            "mesh-exit-fixture",
            "private",
        ] {
            model.nodes.push(chain(vec![hop(id), hop("last")]));
            let draft = capture(&model);
            assert!(draft.selected(&keys).is_err());
            assert!(
                !serde_json::to_string(&draft)
                    .unwrap()
                    .contains("fixture-field")
            );
            model.nodes.pop();
        }
    }

    #[test]
    fn reject_unreviewed_references_unsafe_sources_and_oversize_groups() {
        let mut model = AppModel::default();
        model.routing.rules.push(rule_using("fixture"));
        model.routing.rule_sets.push(custom());
        let mut bundle = capture(&model);
        bundle
            .outbound_names
            .insert("extra".into(), "Unapproved".into());
        assert!(bundle.validate().is_err());
        model
            .routing
            .rule_sets
            .last_mut()
            .unwrap()
            .url
            .push_str("?fixture");
        assert!(
            capture(&model)
                .selected(&["rule:chosen".into()].into())
                .is_err()
        );
        let group = RouteRuleGroup {
            rules: vec![rule_using("fixture"); MAX_ITEMS],
            ..Default::default()
        };
        let bundle = Bundle {
            items: vec![Item::Group(group)],
            ..Default::default()
        };
        assert!(
            bundle
                .validate()
                .unwrap_err()
                .to_string()
                .contains("一万项")
        );
    }

    #[test]
    fn subscription_is_opt_in_and_old_row_fields_default() {
        let mut model = AppModel::default();
        let mut sub = Subscription::new("Example", "https://subscription.example.test/list");
        sub.headers
            .insert("X-Fixture".into(), "fixture-field".into());
        let mut node = proxy("portable", 1080);
        node.source = NodeSource::Subscription;
        node.subscription_id = Some(sub.id.clone());
        model.nodes.push(node);
        let draft = Bundle::capture(&model, &[sub], &[], &Category::ALL.into());
        assert!(draft.is_sensitive());
        let selected = draft.selected(&["node:portable".into()].into()).unwrap();
        assert!(!selected.is_sensitive());
        assert!(
            matches!(&selected.items[0], Item::Node(n) if n.subscription_id.is_none() && n.source == NodeSource::Import)
        );
        assert!(
            !serde_json::to_string(&draft.catalog())
                .unwrap()
                .contains("fixture-field")
        );
        let old: ShareRow =
            serde_json::from_str(r#"{"key":"node:test","category":"nodes","name":"example"}"#)
                .unwrap();
        assert!(old.dependencies.is_empty() && old.references.is_empty());
    }

    #[test]
    fn legacy_ssh_settings_cannot_enable_access_or_relax_local_policy() {
        let mut model = AppModel::default();
        let profile = MeshProfile {
            provider: MeshProvider::Tailscale,
            ..Default::default()
        };
        let mut incoming = Bundle::capture(
            &model,
            &[],
            std::slice::from_ref(&profile),
            &[Category::Networks].into(),
        );
        let keys = [incoming.items[0].key()].into();
        let Item::Network(wire) = &mut incoming.items[0] else {
            unreachable!()
        };
        wire.tailscale.ssh_server.enabled = true;
        let mut networks = Vec::new();
        incoming
            .merge(
                &keys,
                &mut model,
                &mut vec![],
                &mut networks,
                &BTreeSet::new(),
            )
            .unwrap();
        assert!(!networks[0].tailscale.ssh_server.enabled);
        networks[0].tailscale.ssh_server.enabled = true;
        networks[0].tailscale.ssh_server.disable_forwarding = true;
        let old = networks[0].tailscale.ssh_server.clone();
        incoming
            .merge(
                &keys,
                &mut model,
                &mut vec![],
                &mut networks,
                &BTreeSet::new(),
            )
            .unwrap();
        assert_eq!(networks[0].tailscale.ssh_server, old);
        let Item::Network(wire) = &mut incoming.items[0] else {
            unreachable!()
        };
        wire.control_url = "https://alternate.example.test".into();
        assert!(
            incoming
                .merge(
                    &keys,
                    &mut model,
                    &mut vec![],
                    &mut networks,
                    &BTreeSet::new()
                )
                .is_err()
        );
    }
}

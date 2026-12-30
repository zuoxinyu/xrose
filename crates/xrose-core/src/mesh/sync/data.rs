//! Portable data and item-level reconciliation. The receiving device owns its listeners and identity.
use crate::{
    Error, Result,
    mesh::{MeshProfile, MeshProvider},
    model::{AppModel, ChainHop, Node, NodeSource, RouteRule, RouteRuleGroup, RuleSet},
    subscription::Subscription,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod selection;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Nodes,
    Subscriptions,
    Networks,
    Rules,
}
impl Category {
    pub const ALL: [Self; 4] = [
        Self::Nodes,
        Self::Subscriptions,
        Self::Networks,
        Self::Rules,
    ];
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub(crate) enum Item {
    Node(Node),
    Subscription(Subscription),
    Network(MeshProfile),
    Rule(RouteRule),
    Group(RouteRuleGroup),
    Set(RuleSet),
}
impl Item {
    fn parts(&self) -> (Category, &str, &str, &str) {
        match self {
            Self::Node(n) => (Category::Nodes, "node", &n.id, &n.name),
            Self::Subscription(s) => (Category::Subscriptions, "sub", &s.id, &s.name),
            Self::Network(p) => (Category::Networks, "mesh", &p.id, &p.name),
            Self::Rule(r) => (Category::Rules, "rule", &r.id, &r.name),
            Self::Group(g) => (Category::Rules, "group", &g.id, &g.name),
            Self::Set(s) => (Category::Rules, "set", &s.tag, &s.tag),
        }
    }
    pub fn key(&self) -> String {
        let (_, kind, id, _) = self.parts();
        format!("{kind}:{id}")
    }
}
#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Bundle {
    pub items: Vec<Item>,
    #[serde(default)]
    outbound_names: BTreeMap<String, String>,
    #[serde(skip)]
    baseline: String,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Difference {
    New,
    Conflict,
    Identical,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewRow {
    pub key: String,
    pub category: Category,
    pub name: String,
    pub difference: Difference,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub references: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShareRow {
    pub key: String,
    pub category: Category,
    pub name: String,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub references: Vec<String>,
}

fn portable_mesh(p: &MeshProfile) -> MeshProfile {
    // Project only the active provider. Old options from another provider can
    // still contain credentials, and SSH access is always a local decision.
    let mut value = MeshProfile {
        id: p.id.clone(),
        name: p.name.clone(),
        provider: p.provider,
        // The device hostname is local and must not be sent with portable settings.
        hostname: "xrose".into(),
        remote_subnets: p.configured_remote_subnets().to_vec(),
        ..Default::default()
    };
    match p.provider {
        MeshProvider::EasyTier => {
            value.network_name = p.network_name.clone();
            value.network_secret = p.network_secret.clone();
            value.peers = p.peers.clone();
            value.easytier = super::super::EasyTierOptions {
                config_server: super::super::EasyTierConfigServer {
                    enabled: p.easytier.config_server.enabled,
                    server_url: p.easytier.config_server.server_url.clone(),
                    username: p.easytier.config_server.username.clone(),
                    machine_id: String::new(),
                    clear_username: false,
                },
                acl: Default::default(),
                device: Default::default(),
                listeners: Vec::new(),
                mapped_listeners: Vec::new(),
                vpn_portal: Default::default(),
                secure_mode: super::super::EasyTierSecureMode {
                    enabled: p.easytier.secure_mode.enabled,
                    private_key: Default::default(),
                    clear_private_key: false,
                },
                ..p.easytier.clone()
            };
        }
        MeshProvider::Tailscale => {
            value.control_url = p.control_url.clone();
            value.tailscale.advertise_tags = p.tailscale.advertise_tags.clone();
        }
    }
    value
}
fn portable_sub(s: &Subscription) -> Subscription {
    let mut copy = Subscription::new(&s.name, &s.url);
    copy.id = s.id.clone();
    copy.enabled = s.enabled;
    copy.user_agent = s.user_agent.clone();
    copy.headers = s.headers.clone();
    copy.update_interval_secs = s.update_interval_secs;
    copy.custom_update_interval_secs = s.custom_update_interval_secs;
    copy.import_routing = s.import_routing;
    copy.import_dns = s.import_dns;
    copy
}

impl Bundle {
    pub fn capture(
        model: &AppModel,
        subs: &[Subscription],
        networks: &[MeshProfile],
        categories: &BTreeSet<Category>,
    ) -> Self {
        Self::collect(model, subs, networks, categories, true)
    }
    pub fn local(model: &AppModel, subs: &[Subscription], networks: &[MeshProfile]) -> Self {
        // Changes to private settings and group membership must also expire
        // a preview. Stream into an in-memory digest, not a second JSON copy.
        use sha2::{Digest, Sha256};
        struct Baseline(Sha256);
        impl std::io::Write for Baseline {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.update(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut bundle = Self::collect(model, subs, networks, &Category::ALL.into(), false);
        let mut digest = Baseline(Sha256::new());
        // The projection already compares portable nodes and subscriptions.
        // Do not bind a preview to timestamps, health or refresh metadata.
        let settings = (
            &model.groups,
            &model.default_group,
            &model.name,
            &model.work_mode,
            &model.inbounds,
            &model.dns,
            &model.mesh_mode,
            &model.routing,
            networks,
        );
        bundle.baseline = if serde_json::to_writer(&mut digest, &settings).is_ok() {
            hex::encode(digest.0.finalize())
        } else {
            // A baseline that could not be serialized must never match a retry.
            crate::util::new_id("unavailable")
        };
        bundle
    }
    fn collect(
        model: &AppModel,
        subs: &[Subscription],
        networks: &[MeshProfile],
        categories: &BTreeSet<Category>,
        sharing: bool,
    ) -> Self {
        let mut items = Vec::new();
        if categories.contains(&Category::Nodes) {
            items.extend(
                model
                    .nodes
                    .iter()
                    .filter(|n| {
                        selection::portable_node(n)
                            && !(sharing
                                && n.is_chain()
                                && matches!(n.chain_hops.first(), Some(ChainHop::Group(_)))
                                && model.node_in_cycle(&n.id))
                    })
                    .cloned()
                    .map(|mut n| {
                        n.sort = 0;
                        Item::Node(n)
                    }),
            );
        }
        if categories.contains(&Category::Subscriptions) {
            items.extend(subs.iter().map(|s| Item::Subscription(portable_sub(s))));
        }
        if categories.contains(&Category::Networks) {
            items.extend(networks.iter().map(|p| Item::Network(portable_mesh(p))));
        }
        if categories.contains(&Category::Rules) {
            let mut tags = BTreeSet::new();
            for configured in &model.routing.rule_sets {
                let set = if crate::adapters::default_rule_set(&configured.tag).is_some() {
                    crate::adapters::resolve_rule_set(model, &configured.tag)
                        .unwrap_or_else(|| configured.clone())
                } else {
                    configured.clone()
                };
                if !sharing
                    || !tags.insert(set.tag.clone())
                    || crate::adapters::default_rule_set(&set.tag).as_ref() != Some(&set)
                {
                    items.push(Item::Set(set));
                }
            }
            items.extend(model.routing.rule_groups.iter().cloned().map(Item::Group));
            items.extend(
                model
                    .routing
                    .rules
                    .iter()
                    .filter(|r| !sharing || !r.is_preset_managed())
                    .cloned()
                    .map(Item::Rule),
            );
            // A mirror can replace an implicit built-in even without a saved definition.
            if sharing {
                let implicit: BTreeSet<_> = items
                    .iter()
                    .flat_map(Item::rules)
                    .flat_map(selection::rule_tags)
                    .filter(|tag| !tags.contains(tag))
                    .collect();
                for tag in implicit {
                    if let Some(set) = crate::adapters::resolve_rule_set(model, &tag)
                        && crate::adapters::default_rule_set(&tag).as_ref() != Some(&set)
                    {
                        items.push(Item::Set(set));
                    }
                }
            }
        }
        let referenced: BTreeSet<_> = items.iter().flat_map(Item::group_ids).collect();
        let outbound_names = model
            .groups
            .iter()
            .filter(|g| g.enabled && (!sharing || referenced.contains(g.id.as_str())))
            .map(|g| (g.id.clone(), g.name.clone()))
            .collect();
        Self {
            items,
            outbound_names,
            baseline: String::new(),
        }
    }
    /// Translate references to an existing destination identity before comparing or merging.
    pub fn resolve_local_ids(&mut self, local: &Self) {
        let subscriptions: BTreeMap<_, _> = local
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Subscription(s) => Some((&s.url, &s.id)),
                _ => None,
            })
            .collect();
        let ids: BTreeSet<_> = subscriptions.values().copied().collect();
        let aliases: BTreeMap<_, _> = self
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Subscription(s) if !ids.contains(&s.id) => subscriptions
                    .get(&s.url)
                    .map(|id| (s.id.clone(), (*id).clone())),
                _ => None,
            })
            .collect();
        let linked_subs: BTreeSet<_> = self
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Subscription(s) => Some(s.id.clone()),
                _ => None,
            })
            .chain(aliases.values().cloned())
            .collect();
        let mut group_aliases = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (id, name) in &self.outbound_names {
            let target = if local.outbound_names.contains_key(id) {
                id
            } else {
                let mut found = local.outbound_names.iter().filter(|(_, n)| *n == name);
                match (found.next(), found.next()) {
                    (Some((target, _)), None) => target,
                    _ => id,
                }
            };
            group_aliases.insert(id.clone(), target.clone());
            names.insert(
                target.clone(),
                local.outbound_names.get(target).unwrap_or(name).clone(),
            );
        }
        self.outbound_names = names;
        let resolve = |r: &mut RouteRule| {
            if let Some(target) = r.action.group.as_ref().and_then(|id| group_aliases.get(id)) {
                r.action.group = Some(target.clone());
            }
        };
        for item in &mut self.items {
            match item {
                Item::Node(n) => {
                    if let Some(id) = n.subscription_id.as_ref().and_then(|id| aliases.get(id)) {
                        n.subscription_id = Some(id.clone());
                    } else if n
                        .subscription_id
                        .as_ref()
                        .is_some_and(|id| !linked_subs.contains(id))
                    {
                        // Older senders could include an ID without sharing its definition.
                        n.subscription_id = None;
                        n.source = NodeSource::Import;
                    }
                    for hop in &mut n.chain_hops {
                        if let ChainHop::Group(id) = hop
                            && let Some(target) = group_aliases.get(id)
                        {
                            *id = target.clone();
                        }
                    }
                }
                Item::Rule(r) => resolve(r),
                Item::Group(g) => g.rules.iter_mut().for_each(&resolve),
                _ => {}
            }
        }
    }
    pub fn review(&self, local: &Bundle) -> Vec<ReviewRow> {
        let existing: BTreeMap<_, _> = local.items.iter().map(|i| (i.key(), i)).collect();
        let index = selection::Index::new(self);
        let targets = self.node_targets(local);
        let urls: BTreeMap<_, _> = local
            .items
            .iter()
            .filter_map(|i| {
                if let Item::Subscription(s) = i {
                    Some((&s.url, s))
                } else {
                    None
                }
            })
            .collect();
        let known_subs: BTreeSet<_> = urls.values().map(|s| &s.id).collect();
        self.items
            .iter()
            .map(|i| {
                let key = i.key();
                let old = existing.get(&key).copied();
                let same = match i {
                    Item::Node(n) => targets.get(&n.id).map(|&other| {
                        let mut n = n.clone();
                        remap_node(&mut n, &targets);
                        n.sort = other.sort;
                        if n.subscription_id
                            .as_ref()
                            .is_some_and(|id| !known_subs.contains(id))
                            && other.subscription_id.is_none()
                            && other.source == NodeSource::Import
                        {
                            n.subscription_id = None;
                            n.source = NodeSource::Import;
                        }
                        n == *other
                    }),
                    Item::Subscription(s) => {
                        let other = if let Some(Item::Subscription(old)) = old {
                            Some(old)
                        } else {
                            urls.get(&s.url).copied()
                        };
                        other.map(|other| {
                            let mut s = s.clone();
                            s.id = other.id.clone();
                            s == *other
                        })
                    }
                    Item::Set(set) => {
                        old.map(|o| matches!(o, Item::Set(old) if same_set(set, old)))
                    }
                    Item::Network(p) => {
                        old.map(|o| matches!(o, Item::Network(old) if portable_mesh(p) == *old))
                    }
                    Item::Group(g) => old.map(|o| match o {
                        Item::Group(local) => {
                            let mut value = local.clone();
                            let ids: BTreeSet<_> = g.rules.iter().map(|r| &r.id).collect();
                            value.rules.retain(|r| ids.contains(&r.id));
                            value == *g
                        }
                        _ => false,
                    }),
                    _ => old.map(|o| o == i),
                };
                let difference = match same {
                    Some(true) => Difference::Identical,
                    Some(false) => Difference::Conflict,
                    None => Difference::New,
                };
                let row = index.describe(i);
                ReviewRow {
                    key,
                    category: row.category,
                    name: row.name,
                    difference,
                    sensitive: row.sensitive,
                    dependencies: row.dependencies,
                    references: row.references,
                }
            })
            .collect()
    }

    // Keep source keys on the wire and in review. Resolve destinations against
    // the immutable baseline, never against another incoming edit.
    fn node_targets<'a>(&self, local: &'a Bundle) -> BTreeMap<String, &'a Node> {
        let mut ids = BTreeMap::new();
        let mut fingerprints = BTreeMap::new();
        for item in &local.items {
            if let Item::Node(n) = item {
                ids.insert(&n.id, n);
                fingerprints.insert(n.fingerprint(), n);
            }
        }
        self.items
            .iter()
            .filter_map(|item| {
                let Item::Node(n) = item else {
                    return None;
                };
                ids.get(&n.id)
                    .or_else(|| fingerprints.get(&n.fingerprint()))
                    .map(|&old| (n.id.clone(), old))
            })
            .collect()
    }

    pub fn merge(
        &self,
        keys: &BTreeSet<String>,
        model: &mut AppModel,
        subs: &mut Vec<Subscription>,
        networks: &mut Vec<MeshProfile>,
        active_mesh: &BTreeSet<String>,
    ) -> Result<()> {
        self.validate()?;
        let local = Self::collect(model, subs, networks, &Category::ALL.into(), false);
        let mut incoming = self.clone();
        incoming.resolve_local_ids(&local);
        let rows = incoming.review(&local);
        let mut approved = keys.clone();
        approved.extend(
            rows.iter()
                .filter(|r| r.difference == Difference::Identical)
                .map(|r| r.key.clone()),
        );
        let mut required = keys.clone();
        for row in rows.iter().filter(|r| keys.contains(&r.key)) {
            if row.dependencies.iter().any(|key| !approved.contains(key)) {
                return Err(Error::config(
                    "所选项目缺少必需的节点或规则集，请一并勾选后合并",
                ));
            }
            required.extend(row.dependencies.iter().cloned());
        }
        let targets = incoming.node_targets(&local);
        let mut destinations = BTreeSet::new();
        let mut fingerprints = BTreeSet::new();
        let mut expected_sets = BTreeMap::new();
        let mut required_tags = BTreeSet::new();
        for item in &incoming.items {
            if !required.contains(&item.key()) {
                continue;
            }
            if item
                .group_ids()
                .any(|id| !local.outbound_names.contains_key(id))
            {
                return Err(Error::config(
                    "引用的出站组不存在、已禁用或名称不唯一，请先在本机配置对应出站组",
                ));
            }
            required_tags.extend(item.rules().iter().flat_map(selection::rule_tags));
            match item {
                Item::Set(set) => {
                    expected_sets.insert(set.tag.clone(), set.clone());
                }
                Item::Node(n) => {
                    let target = targets.get(&n.id).copied().unwrap_or(n);
                    if model
                        .node(&n.id)
                        .is_some_and(|old| !selection::portable_node(old))
                        || !selection::portable_node(target)
                        || target.is_chain() != n.is_chain()
                        || !destinations.insert(&target.id)
                        || !fingerprints.insert(n.fingerprint())
                    {
                        return Err(Error::config(
                            "多个节点指向同一目标或与本机保留节点冲突，请检查后重试",
                        ));
                    }
                }
                _ => {}
            }
        }
        for tag in required_tags {
            if !expected_sets.contains_key(&tag) {
                let builtin = crate::adapters::default_rule_set(&tag)
                    .ok_or_else(|| Error::config("请一并选择依赖的规则集"))?;
                expected_sets.insert(tag, builtin);
            }
        }
        let mut candidate = model.clone();
        let mut next_subs = subs.clone();
        let mut next_networks = networks.clone();
        incoming.apply(
            keys,
            &mut candidate,
            &mut next_subs,
            &mut next_networks,
            active_mesh,
            &targets,
        )?;
        for (tag, expected) in expected_sets {
            if !crate::adapters::resolve_rule_set(&candidate, &tag)
                .is_some_and(|s| same_set(&s, &expected))
            {
                return Err(Error::config(
                    "本机规则集来源或更新设置与共享配置不一致，请核对后再合并",
                ));
            }
        }
        (*model, *subs, *networks) = (candidate, next_subs, next_networks);
        Ok(())
    }

    fn apply(
        &self,
        keys: &BTreeSet<String>,
        model: &mut AppModel,
        subs: &mut Vec<Subscription>,
        networks: &mut Vec<MeshProfile>,
        active_mesh: &BTreeSet<String>,
        targets: &BTreeMap<String, &Node>,
    ) -> Result<()> {
        let selected: Vec<_> = self
            .items
            .iter()
            .filter(|i| keys.contains(&i.key()))
            .collect();
        if selected.is_empty() || selected.len() != keys.len() {
            return Err(Error::config("请选择需要合并的项目"));
        }
        let mut adds = Vec::new();
        // Resolve subscription references even when an equivalent local subscription has a different ID.
        let sub_urls: BTreeMap<_, _> = self
            .items
            .iter()
            .filter_map(|i| {
                if let Item::Subscription(s) = i {
                    Some((&s.id, &s.url))
                } else {
                    None
                }
            })
            .collect();
        let mut extra_rules = Vec::new();
        let mut changed_rules = false;
        for item in selected {
            match item {
                Item::Subscription(s) => {
                    let value = portable_sub(s);
                    let index = subs
                        .iter()
                        .position(|x| x.id == s.id)
                        .or_else(|| subs.iter().position(|x| x.url == s.url));
                    if let Some(index) = index {
                        let old = &mut subs[index];
                        let sort = old.sort;
                        let id = old.id.clone();
                        *old = value;
                        old.sort = sort;
                        old.id = id;
                    } else if !subs.iter().any(|x| x.url == s.url) {
                        let mut value = value;
                        value.sort = subs.len() as i64;
                        subs.push(value);
                    }
                }
                Item::Network(p) => {
                    if active_mesh.contains(&p.id) {
                        return Err(Error::config("请先断开要更新的组网，再合并配置"));
                    }
                    let mut value = portable_mesh(p);
                    if let Some(old) = networks.iter_mut().find(|x| x.id == p.id) {
                        if old.provider != p.provider {
                            return Err(Error::config("同一组网标识对应不同类型，无法合并"));
                        }
                        if p.provider == MeshProvider::Tailscale
                            && old.control_url != value.control_url
                        {
                            return Err(Error::config(
                                "不能通过共享配置更改已保存组网的控制端，请在本机修改",
                            ));
                        }
                        if p.provider == MeshProvider::EasyTier
                            && (old.easytier.config_server.enabled
                                != value.easytier.config_server.enabled
                                || (old.easytier.config_server.enabled
                                    && old.easytier.config_server.effective_server_url()
                                        != value.easytier.config_server.effective_server_url()))
                        {
                            return Err(Error::config(
                                "不能通过共享配置更改已保存组网的配置服务器，请在本机修改",
                            ));
                        }
                        value.easytier.config_server.machine_id =
                            old.easytier.config_server.machine_id.clone();
                        if value.easytier.config_server.enabled
                            && value.easytier.config_server.machine_id.trim().is_empty()
                        {
                            value.easytier.config_server.machine_id =
                                uuid::Uuid::new_v4().to_string();
                        }
                        if value.provider == MeshProvider::EasyTier
                            && value.easytier.auto_remote_subnets
                        {
                            value.remote_subnets.clone_from(&old.remote_subnets);
                        }
                        value.easytier.acl = old.easytier.acl.clone();
                        value.auto_reconnect = old.auto_reconnect;
                        value.easytier.device = old.easytier.device.clone();
                        value.easytier.listeners = old.easytier.listeners.clone();
                        value.easytier.mapped_listeners = old.easytier.mapped_listeners.clone();
                        value.easytier.vpn_portal = old.easytier.vpn_portal.clone();
                        value.easytier.secure_mode.private_key =
                            old.easytier.secure_mode.private_key.clone();
                        if value.easytier.secure_mode.enabled
                            && value.easytier.secure_mode.private_key.0.trim().is_empty()
                        {
                            value.easytier.secure_mode.private_key = super::super::MeshSecret(
                                super::super::easytier_options::generate_x25519_private_key()?,
                            );
                        }
                        value.hostname = old.hostname.clone();
                        value.ipv4 = old.ipv4.clone();
                        value.ipv6 = old.ipv6.clone();
                        value.exit_node = old.exit_node.clone();
                        value.outbound_port = old.outbound_port;
                        value.outbound_secret = old.outbound_secret.clone();
                        value.advertised_subnets = old.advertised_subnets.clone();
                        value.advertise_exit_node = old.advertise_exit_node;
                        value.exit_routing = old.exit_routing;
                        value.port_forwards = old.port_forwards.clone();
                        value.service_forwards = old.service_forwards.clone();
                        let tags = value.tailscale.advertise_tags;
                        value.tailscale = old.tailscale.clone();
                        if p.provider == MeshProvider::Tailscale
                            && !value.tailscale.ssh_server.enabled
                        {
                            value.tailscale.advertise_tags = tags;
                        }
                        value.validate()?;
                        *old = value;
                    } else {
                        value.hostname = super::super::local_device_name();
                        if value.easytier.config_server.enabled
                            && value.easytier.config_server.machine_id.trim().is_empty()
                        {
                            value.easytier.config_server.machine_id =
                                uuid::Uuid::new_v4().to_string();
                        }
                        if value.easytier.secure_mode.enabled
                            && value.easytier.secure_mode.private_key.0.trim().is_empty()
                        {
                            value.easytier.secure_mode.private_key = super::super::MeshSecret(
                                super::super::easytier_options::generate_x25519_private_key()?,
                            );
                        }
                        value.validate()?;
                        networks.push(value);
                    }
                }
                Item::Set(s) => {
                    let mut set = s.clone();
                    if let Some(old) = model.routing.rule_sets.iter().find(|v| v.tag == s.tag) {
                        set.id = old.id.clone();
                    } else if model
                        .routing
                        .rule_sets
                        .iter()
                        .any(|other| other.id == set.id)
                    {
                        set.id.clear();
                    }
                    set.ensure_id();
                    upsert(&mut model.routing.rule_sets, set, |v| v.tag == s.tag);
                    changed_rules = true;
                }
                Item::Group(g) => {
                    let mut group = g.clone();
                    // Import the group's metadata and incoming rules, retaining local-only children.
                    if let Some(old) = model.routing.rule_groups.iter().find(|v| v.id == g.id) {
                        let ids: BTreeSet<_> = group.rules.iter().map(|r| r.id.clone()).collect();
                        group
                            .rules
                            .extend(old.rules.iter().filter(|r| !ids.contains(&r.id)).cloned());
                    }
                    upsert(&mut model.routing.rule_groups, group, |v| v.id == g.id);
                    changed_rules = true;
                }
                Item::Rule(r) => {
                    let mut r = r.clone();
                    r.preset_managed = Some(false);
                    if let Some(old) = model.routing.rules.iter_mut().find(|v| v.id == r.id) {
                        *old = r
                    } else {
                        extra_rules.push(r);
                    }
                    changed_rules = true;
                }
                Item::Node(n) => adds.push(n.clone()),
            }
        }
        model.routing.rules.splice(0..0, extra_rules);
        if changed_rules {
            let mut ids = BTreeSet::new();
            if model
                .routing
                .rules
                .iter()
                .chain(model.routing.rule_groups.iter().flat_map(|g| &g.rules))
                .any(|r| r.id.is_empty() || !ids.insert(&r.id))
            {
                return Err(Error::config("规则已位于其他分组，请先处理重复的规则标识"));
            }
            crate::route::transfer::export(model, &crate::route::transfer::ExportScope::All)?;
        }
        let mut new_nodes = Vec::new();
        let mut group_chains = Vec::new();
        let mut changed = BTreeSet::new();
        for mut n in adds {
            if let Some(id) = &n.subscription_id
                && !subs
                    .iter()
                    .any(|s| &s.id == id && sub_urls.get(id).is_none_or(|url| &s.url == *url))
            {
                n.subscription_id = sub_urls
                    .get(id)
                    .and_then(|url| subs.iter().find(|s| &s.url == *url))
                    .map(|s| s.id.clone());
                if n.subscription_id.is_none() {
                    n.source = NodeSource::Import;
                }
            }
            remap_node(&mut n, targets);
            changed.insert(n.id.clone());
            if let Some(old) = model.node_mut(&n.id) {
                n.sort = old.sort;
                *old = n;
            } else if matches!(n.chain_hops.first(), Some(ChainHop::Group(_))) {
                // Never automatically attach a chain to a group it can reach.
                group_chains.push(n);
            } else {
                new_nodes.push(n);
            }
        }
        if changed.is_empty() {
            return Ok(());
        }
        let count = new_nodes.len();
        if model.add_nodes(new_nodes) != count {
            return Err(Error::config("共享节点与本机节点重复，请重新核对"));
        }
        for mut chain in group_chains {
            chain.sort = model.nodes.len() as i64;
            model.nodes.push(chain);
        }
        // The wire has already checked hop structure. Validate the mapped graph
        // once as a batch instead of cloning the whole model for every draft.
        model.validate_chain_graph()?;
        for n in model.nodes.iter().filter(|n| n.is_chain()) {
            if !changed.contains(&n.id)
                && !n
                    .chain_hops
                    .iter()
                    .any(|hop| matches!(hop, ChainHop::Node(id) if changed.contains(id)))
            {
                continue;
            }
            if let Some(ChainHop::Group(id)) = n.chain_hops.first()
                && !model.group(id).is_some_and(|g| {
                    g.enabled
                        && g.members.iter().any(|member| {
                            model.node(member).is_some_and(|m| m.enabled)
                                && model.chain_entry_allows(&n.chain_hops, member)
                        })
                })
            {
                return Err(Error::config(
                    "代理链首跳出站组没有可用成员，请先调整本机出站组",
                ));
            }
            model
                .validate_chain_transports(&n.chain_hops)
                .map_err(|_| Error::config("代理链跳点的传输方式不兼容，请检查 UDP 转发设置"))?;
        }
        Ok(())
    }
}

fn same_set(a: &RuleSet, b: &RuleSet) -> bool {
    a.tag == b.tag
        && a.url == b.url
        && a.format == b.format
        && a.download_detour == b.download_detour
        && a.update_interval_hours == b.update_interval_hours
}

fn remap_node(node: &mut Node, targets: &BTreeMap<String, &Node>) {
    if let Some(target) = targets.get(&node.id) {
        node.id = target.id.clone();
    }
    for hop in &mut node.chain_hops {
        if let ChainHop::Node(id) = hop
            && let Some(target) = targets.get(id)
        {
            *id = target.id.clone();
        }
    }
}
fn upsert<T>(list: &mut Vec<T>, value: T, matches: impl Fn(&T) -> bool) {
    if let Some(old) = list.iter_mut().find(|v| matches(v)) {
        *old = value;
    } else {
        list.push(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GroupKind, Matchers, OutboundGroup, Protocol, RouteAction};
    #[test]
    fn syncing_easytier_preferences_does_not_publish_or_override_local_forwarding() {
        let mut source = MeshProfile {
            hostname: "xrose-demo-sender".into(),
            network_name: "fixture".into(),
            network_secret: crate::mesh::MeshSecret("fixture".into()),
            peers: vec!["tcp://192.0.2.1:11010".into()],
            ..Default::default()
        };
        let mut local = source.clone();
        local.hostname = "custom-receiver".into();
        let service = crate::mesh::ServiceForward {
            protocol: crate::mesh::ForwardProtocol::Tcp,
            port: 18080,
            target: "127.0.0.1:8080".parse().unwrap(),
            http: None,
        };
        source.service_forwards.push(service.clone());
        local.service_forwards.push(crate::mesh::ServiceForward {
            port: 18081,
            ..service
        });
        let priv_key = crate::mesh::easytier_options::generate_x25519_private_key().unwrap();
        let local_services = local.service_forwards.clone();
        local.easytier.device.tcp_hole_punching = false;
        local.easytier.listeners = vec!["tcp://0.0.0.0:11011".into()];
        local.ipv6 = "fd00:126::2/64".into();
        source.easytier.latency_first = true;
        source.easytier.auto_remote_subnets = true;
        source.remote_subnets = vec!["192.0.2.0/24".into()];
        local.remote_subnets = vec!["198.51.100.0/24".into()];
        source.easytier.device.system_forwarding = true;
        source.easytier.listeners = vec!["tcp://0.0.0.0:11010".into()];
        source.easytier.vpn_portal.enabled = true;
        source.easytier.secure_mode.enabled = true;
        source.easytier.secure_mode.private_key = crate::mesh::MeshSecret(priv_key);
        source.ipv6 = "fd00:126::1/64".into();
        let mut model = AppModel::default();
        let bundle = Bundle::capture(&model, &[], &[source], &Category::ALL.into());
        let Item::Network(shared) = &bundle.items[0] else {
            panic!("expected a network")
        };
        assert!(shared.easytier.latency_first && !shared.easytier.device.system_forwarding);
        assert!(shared.easytier.auto_remote_subnets && shared.remote_subnets.is_empty());
        assert!(shared.easytier.listeners.is_empty());
        assert!(!shared.easytier.vpn_portal.enabled);
        assert!(shared.easytier.secure_mode.enabled);
        assert!(shared.easytier.secure_mode.private_key.0.is_empty());
        assert!(shared.ipv6.is_empty());
        assert!(shared.service_forwards.is_empty());
        assert_eq!(shared.hostname, "xrose");
        let mut local = vec![local];
        bundle
            .merge(
                &[bundle.items[0].key()].into(),
                &mut model,
                &mut vec![],
                &mut local,
                &BTreeSet::new(),
            )
            .unwrap();
        assert!(local[0].easytier.latency_first);
        assert!(local[0].easytier.auto_remote_subnets);
        assert_eq!(local[0].remote_subnets, ["198.51.100.0/24"]);
        assert!(local[0].configured_remote_subnets().is_empty());
        assert_eq!(local[0].service_forwards, local_services);
        assert_eq!(local[0].hostname, "custom-receiver");
        assert_eq!(local[0].easytier.listeners, ["tcp://0.0.0.0:11011"]);
        assert_eq!(local[0].ipv6, "fd00:126::2/64");
        assert!(!local[0].easytier.secure_mode.private_key.0.is_empty());
        assert!(
            !local[0].easytier.device.tcp_hole_punching
                && !local[0].easytier.device.system_forwarding
        );
    }

    #[test]
    fn syncing_tailscale_preferences_preserves_local_options_and_inbound() {
        let local_taildrop = if cfg!(windows) {
            r"C:\Temp\taildrop-local".to_owned()
        } else {
            "/var/tmp/taildrop-local".to_owned()
        };
        let sender_taildrop = if cfg!(windows) {
            r"C:\Temp\taildrop-sender".to_owned()
        } else {
            "/var/tmp/taildrop-sender".to_owned()
        };
        let mut source = MeshProfile {
            provider: crate::mesh::MeshProvider::Tailscale,
            hostname: "xrose-demo-sender".into(),
            control_url: "https://control.example.test".into(),
            tailscale: crate::mesh::TailscaleOptions {
                auth_key: crate::mesh::MeshSecret("tskey-auth-fixture-sender".into()),
                ephemeral: true,
                advertise_tags: vec!["tag:server".into()],
                allow_inbound: true,
                ssh_server: crate::mesh::TailscaleSshServerOptions {
                    enabled: true,
                    disable_pty: true,
                    disable_sftp: false,
                    disable_forwarding: true,
                },
                taildrop_directory: sender_taildrop,
                listen_port: 41642,
                control_proxy: crate::mesh::MeshSecret("socks5://127.0.0.1:1081".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let local = MeshProfile {
            id: source.id.clone(),
            name: source.name.clone(),
            provider: crate::mesh::MeshProvider::Tailscale,
            hostname: "custom-receiver".into(),
            control_url: source.control_url.clone(),
            tailscale: crate::mesh::TailscaleOptions {
                auth_key: crate::mesh::MeshSecret("tskey-auth-fixture-local".into()),
                ephemeral: false,
                advertise_tags: vec!["tag:old".into()],
                allow_inbound: true,
                ssh_server: Default::default(),
                taildrop_directory: local_taildrop.clone(),
                listen_port: 41641,
                control_proxy: crate::mesh::MeshSecret("socks5://127.0.0.1:1080".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        source.name = "fixture-ts".into();
        let mut model = AppModel::default();
        let bundle = Bundle::capture(&model, &[], &[source.clone()], &Category::ALL.into());
        let Item::Network(shared) = &bundle.items[0] else {
            panic!("expected a network")
        };
        assert_eq!(shared.tailscale.advertise_tags, vec!["tag:server"]);
        assert_eq!(shared.tailscale.ssh_server, Default::default());
        assert!(shared.tailscale.auth_key.0.is_empty());
        assert!(shared.tailscale.control_proxy.0.is_empty());
        assert!(!shared.tailscale.allow_inbound);
        assert!(!shared.tailscale.ephemeral);
        assert!(shared.tailscale.taildrop_directory.is_empty());
        assert_eq!(shared.tailscale.listen_port, 0);

        let mut local_list = vec![local];
        bundle
            .merge(
                &[bundle.items[0].key()].into(),
                &mut model,
                &mut vec![],
                &mut local_list,
                &BTreeSet::new(),
            )
            .unwrap();
        let merged = &local_list[0].tailscale;
        assert_eq!(merged.advertise_tags, vec!["tag:server"]);
        assert_eq!(merged.ssh_server, Default::default());
        assert_eq!(merged.auth_key.0, "tskey-auth-fixture-local");
        assert_eq!(merged.control_proxy.0, "socks5://127.0.0.1:1080");
        assert_eq!(merged.taildrop_directory, local_taildrop);
        assert_eq!(merged.listen_port, 41641);
        assert!(merged.allow_inbound);
        assert!(!merged.ephemeral);
    }

    #[test]
    fn merges_different_device_ids_and_preserves_local_references_on_repeat() {
        let mut local = AppModel::default();
        let mut remote = AppModel::default();
        let mut a = OutboundGroup::new("fixture", GroupKind::Selector);
        let mut b = a.clone();
        a.id = "local-group".into();
        b.id = "remote-group".into();
        local.groups.push(a.clone());
        remote.groups.push(b.clone());
        let mut sub = Subscription::new("fixture", "https://example.test/list");
        let mut existing = sub.clone();
        existing.id = "local-sub".into();
        sub.id = "remote-sub".into();
        let mut node = Node::new("example", Protocol::Socks, "proxy.example.test", 1080);
        node.source = NodeSource::Subscription;
        node.subscription_id = Some(sub.id.clone());
        remote.add_nodes([node.clone()]);
        let rule = RouteRule::new("example", Matchers::default(), RouteAction::proxy_via(b.id));
        remote.routing.rules.push(rule.clone());
        let mut source = Bundle::capture(&remote, &[sub], &[], &Category::ALL.into());
        let mut subs = vec![existing.clone()];
        let baseline = Bundle::local(&local, &subs, &[]);
        source.resolve_local_ids(&baseline);
        let keys = source
            .review(&baseline)
            .into_iter()
            .filter(|r| r.difference == Difference::New)
            .map(|r| r.key)
            .collect();
        source
            .merge(&keys, &mut local, &mut subs, &mut vec![], &BTreeSet::new())
            .unwrap();
        assert_eq!(subs.len(), 1);
        assert_eq!(
            local.node(&node.id).unwrap().subscription_id.as_ref(),
            Some(&existing.id)
        );
        assert_eq!(
            local
                .routing
                .rules
                .iter()
                .find(|r| r.id == rule.id)
                .unwrap()
                .action
                .group
                .as_ref(),
            Some(&a.id)
        );
        assert!(
            source
                .review(&Bundle::local(&local, &subs, &[]))
                .iter()
                .all(|r| r.difference == Difference::Identical)
        );
    }

    #[test]
    fn easytier_config_server_sync_strips_machine_id_and_blocks_server_change() {
        let source_mesh = MeshProfile {
            id: uuid::Uuid::new_v4().to_string(),
            name: "Web 托管".into(),
            provider: MeshProvider::EasyTier,
            hostname: "source-host".into(),
            easytier: crate::mesh::EasyTierOptions {
                config_server: crate::mesh::EasyTierConfigServer {
                    enabled: true,
                    server_url: "udp://config.example.test:22020".into(),
                    username: crate::mesh::MeshSecret("team-user".into()),
                    machine_id: "source-machine-id".into(),
                    clear_username: false,
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let bundle = Bundle::capture(
            &AppModel::default(),
            &[],
            std::slice::from_ref(&source_mesh),
            &[Category::Networks].into(),
        );
        let Item::Network(shared) = &bundle.items[0] else {
            panic!("expected network item");
        };
        assert!(shared.easytier.config_server.enabled);
        assert!(shared.easytier.config_server.machine_id.is_empty());

        let mut model = AppModel::default();
        let mut subs = Vec::new();
        let mut local_meshes = Vec::new();
        let keys: BTreeSet<String> = bundle.items.iter().map(Item::key).collect();
        bundle
            .merge(
                &keys,
                &mut model,
                &mut subs,
                &mut local_meshes,
                &BTreeSet::new(),
            )
            .unwrap();
        assert_eq!(local_meshes.len(), 1);
        assert!(!local_meshes[0].easytier.config_server.machine_id.is_empty());
        assert_ne!(
            local_meshes[0].easytier.config_server.machine_id,
            "source-machine-id"
        );

        // Attempting to change an existing profile's config server URL via sync must fail.
        let mut hijacked = source_mesh.clone();
        hijacked.easytier.config_server.server_url = "udp://other.example.test:22020".into();
        let bad_bundle = Bundle::capture(
            &AppModel::default(),
            &[],
            &[hijacked],
            &[Category::Networks].into(),
        );
        let err = bad_bundle
            .merge(
                &keys,
                &mut model,
                &mut subs,
                &mut local_meshes,
                &BTreeSet::new(),
            )
            .unwrap_err();
        assert!(err.to_string().contains("配置服务器"));
    }
}

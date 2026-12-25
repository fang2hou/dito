//! The cloud polish form and its inputs (`design:settings/cloud-models/configurations`,
//! `design:settings/cloud-models/failed-test`).

use std::ops::Index;

use dito_core::config::{CloudTextConfiguration, CloudTextConfigurations, CloudTextTarget, CloudTextTemplate};
use dito_core::i18n::{Lang, Tr};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::page::ModelsPage;
use super::text_field_rules::CloudTextField;
use crate::services;
use crate::settings::Ctx;
use crate::theme::Palette;
use crate::ui::{
    self, Cb, ErrorPlacement, FooterTrash, IndexCb, InputState, ParamField, TestButton, TestState, cbk, cbk_idx,
};

/// The inputs outlive a selection: choosing another configuration puts its values into the same inputs.
pub(super) struct CloudTextForm {
    inputs: [Entity<InputState>; 9],
    shown: Option<String>,
    placeholders: Option<(CloudTextTemplate, Lang)>,
    key_reads: ui::Requests,
}

impl CloudTextForm {
    pub(super) fn new(window: &mut Window, cx: &mut Context<ModelsPage>) -> Self {
        Self {
            inputs: CloudTextField::ALL.map(|field| ui::new_input(window, cx, field == CloudTextField::Key)),
            shown: None,
            placeholders: None,
            key_reads: ui::Requests::default(),
        }
    }

    pub(super) fn shown(&self) -> Option<&str> {
        self.shown.as_deref()
    }

    pub(super) fn text(&self, field: CloudTextField, cx: &App) -> String {
        self[field].read(cx).value().to_string()
    }

    pub(super) fn invalid(&self, field: CloudTextField, cx: &App) -> bool {
        field.invalid(&self.text(field, cx))
    }

    /// Setting a value is not an edit, so nothing is saved by this. The key is not read here: when another
    /// configuration is shown, its Key field starts empty and the returned ticket and Keychain account name the lookup
    /// that may [fill](Self::fill_key) it.
    pub(super) fn follow(
        &mut self,
        active: Option<&CloudTextConfiguration>,
        lang: Lang,
        window: &mut Window,
        cx: &mut Context<ModelsPage>,
    ) -> Option<(u64, String)> {
        let id = active.map(|config| config.id.as_str());
        let mut key_read = None;
        if self.shown.as_deref() != id {
            for field in CloudTextField::ALL {
                let value = match (active, field) {
                    (Some(config), _) => field.show(config),
                    (None, _) => String::new(),
                };
                self[field].update(cx, |input, cx| input.set_value(value, window, cx));
            }
            self.shown = id.map(str::to_owned);
            key_read = match active {
                Some(config) => Some((self.key_reads.begin(), config.account())),
                None => {
                    self.key_reads.bump();
                    None
                }
            };
        }
        let wanted = active.map(|config| (config.target.template(), lang));
        if self.placeholders != wanted {
            if let Some((template, lang)) = wanted {
                for field in CloudTextField::ALL {
                    let placeholder = placeholder(field, template, lang);
                    self[field].update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
                }
            }
            self.placeholders = wanted;
        }
        key_read
    }

    /// Puts the mask over a stored key into the Key field, unless another configuration has been shown or the user
    /// has typed a key since the lookup began.
    pub(super) fn fill_key(&self, ticket: u64, key: String, window: &mut Window, cx: &mut Context<ModelsPage>) {
        if self.key_reads.is_current(ticket) {
            self[CloudTextField::Key].update(cx, |input, cx| input.set_value(key, window, cx));
        }
    }

    /// Typing a key supersedes the read still on its way.
    pub(super) fn key_edited(&mut self) {
        self.key_reads.bump();
    }

    pub(super) fn set_name(&self, name: String, window: &mut Window, cx: &mut Context<ModelsPage>) {
        self[CloudTextField::Name].update(cx, |input, cx| input.set_value(name, window, cx));
    }
}

impl Index<CloudTextField> for CloudTextForm {
    type Output = Entity<InputState>;

    fn index(&self, field: CloudTextField) -> &Self::Output {
        &self.inputs[CloudTextField::ALL.iter().position(|f| *f == field).expect("every field is listed in ALL")]
    }
}

pub(crate) fn placeholder(field: CloudTextField, template: CloudTextTemplate, lang: Lang) -> &'static str {
    match (field, template) {
        (CloudTextField::Name, _) => "",
        (CloudTextField::Address, CloudTextTemplate::Azure) => "https://…openai.azure.com/",
        (CloudTextField::Address, CloudTextTemplate::Bedrock) => "ap-northeast-1",
        (CloudTextField::Address, CloudTextTemplate::Compat) => "https://…",
        (CloudTextField::Model, CloudTextTemplate::Azure) => "gpt-6.1-terra",
        (CloudTextField::Model, CloudTextTemplate::Bedrock) => "anthropic.claude-sonnet-4-…",
        (CloudTextField::Model, CloudTextTemplate::Compat) => lang.tr(Tr::ModelsModelPlaceholder),
        (CloudTextField::Key, _) => "••••••••",
        (CloudTextField::Temperature | CloudTextField::TopP | CloudTextField::MaxTokens, _) => {
            lang.tr(Tr::ModelsCloudNumberPlaceholder)
        }
        (CloudTextField::Effort, _) => lang.tr(Tr::ModelsEffortPlaceholder),
        (CloudTextField::Extra, _) => lang.tr(Tr::ModelsExtraPlaceholder),
    }
}

/// The AWS profiles of this Mac. A saved one stays in the list even when the AWS files no longer name it.
pub(crate) fn aws_profile_names(configurations: &CloudTextConfigurations) -> Vec<String> {
    let mut names = services::aws_profiles();
    for configuration in &configurations.items {
        if let CloudTextTarget::Bedrock { profile, .. } = &configuration.target
            && !profile.is_empty()
            && !names.contains(profile)
        {
            names.push(profile.clone());
        }
    }
    names
}

pub(crate) struct AwsProfileSelect<'a> {
    pub(crate) id: &'static str,
    pub(crate) profiles: &'a [String],
    pub(crate) current: &'a str,
    pub(crate) open: bool,
    /// In the look of the Models forms.
    pub(crate) form: bool,
}

impl AwsProfileSelect<'_> {
    pub(crate) fn view(self, c: &Ctx, on_toggle: Cb, on_pick: IndexCb) -> Div {
        let Self { id, profiles, current, open, form } = self;
        if profiles.is_empty() {
            let disabled = ui::select_form_disabled(&c.p, c.t(Tr::ModelsNoProfiles));
            return if form { disabled } else { disabled.h(px(ui::CONTROL_H)) };
        }
        let options: Vec<SharedString> = profiles.iter().map(|name| name.clone().into()).collect();
        let selected = profiles.iter().position(|name| name == current).unwrap_or(0);
        if form {
            ui::select_form(id, &c.p, &options, selected, open, on_toggle, on_pick)
        } else {
            ui::select(id, &c.p, &options, selected, open, None, on_toggle, on_pick)
        }
    }
}

impl ModelsPage {
    pub(super) fn cloud_text_view(&self, c: &Ctx, cx: &mut Context<Self>) -> Div {
        let p = &c.p;
        let col = div().w_full().flex().flex_col().gap(px(18.));
        let cfg = self.st.cfg.get();
        let configurations = cfg.text_model.text_configurations(c.lang);
        let Some(active) = configurations.active() else { return col };
        let template = active.target.template();
        let form = &self.cloud_text.form;

        let first_row = div()
            .w_full()
            .flex()
            .gap(px(16.))
            .child(
                ui::form_field(p, c.t(Tr::ModelsName), form_input(p, &form[CloudTextField::Name]))
                    .w(px(216.))
                    .flex_none(),
            )
            .child(
                ui::form_field(p, c.t(address_label(template)), form_input(p, &form[CloudTextField::Address]))
                    .flex_1()
                    .min_w(px(0.)),
            );
        let credential = match &active.target {
            CloudTextTarget::Bedrock { profile, .. } => {
                ui::form_field(p, c.t(Tr::ModelsAwsProfile), self.cloud_text_aws_profile_select(c, cx, profile))
            }
            CloudTextTarget::Azure { .. } | CloudTextTarget::Compat { .. } => {
                ui::form_field(p, c.t(Tr::ModelsApiKey), form_input(p, &form[CloudTextField::Key]))
            }
        };
        let second_row = div()
            .w_full()
            .flex()
            .gap(px(16.))
            .child(
                ui::form_field(p, c.t(model_label(template)), form_input(p, &form[CloudTextField::Model]))
                    .flex_1()
                    .min_w(px(0.)),
            )
            .child(credential.flex_1().min_w(px(0.)));
        let param = |label: Tr, field: CloudTextField| {
            ParamField::new(c.t(label), &form[field]).invalid(form.invalid(field, cx))
        };
        let parameters = ui::parameter_block(
            p,
            c.t(Tr::ModelsParameters),
            c.t(Tr::ModelsReasoningHint),
            vec![
                param(Tr::ModelsTemperature, CloudTextField::Temperature),
                param(Tr::ModelsTopP, CloudTextField::TopP),
                param(Tr::ModelsMaxTokens, CloudTextField::MaxTokens),
                param(Tr::ModelsReasoningEffort, CloudTextField::Effort),
            ],
            vec![param(Tr::ModelsExtraParameters, CloudTextField::Extra)],
        );
        let removable = configurations.items.len() > 1;
        col.child(first_row).child(second_row).child(parameters).child(self.cloud_text_footer(c, cx, removable))
    }

    fn cloud_text_aws_profile_select(&self, c: &Ctx, cx: &mut Context<Self>, current: &str) -> Div {
        const ID: &str = "cloud-polish-aws-profile";
        AwsProfileSelect { id: ID, profiles: &self.aws_profiles, current, open: self.select == Some(ID), form: true }
            .view(
                c,
                self.toggle_select(cx, ID),
                cbk_idx(cx, |this: &mut Self, i, _, cx| this.pick_cloud_text_aws_profile(i, cx)),
            )
    }

    fn cloud_text_footer(&self, c: &Ctx, cx: &mut Context<Self>, removable: bool) -> Div {
        let state = &self.cloud_text.test;
        ui::form_footer(
            &c.p,
            ui::test_summary(&c.p, c.lang, state, ErrorPlacement::Beside),
            FooterTrash {
                id: "cloud-polish-delete",
                tip: None,
                on_click: removable
                    .then(|| cbk(cx, |this: &mut Self, window, cx| this.ask_delete_cloud_text(window, cx))),
            },
            TestButton {
                id: "cloud-polish-test",
                label: c.t(Tr::ModelsTestConnection),
                width: Some(140.),
                on_click: (*state != TestState::Running)
                    .then(|| cbk(cx, |this: &mut Self, _, cx| this.run_cloud_text_test(cx))),
            },
            Vec::new(),
        )
    }

    fn pick_cloud_text_aws_profile(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(name), Some(id)) =
            (self.aws_profiles.get(index).cloned(), self.cloud_text.form.shown().map(str::to_owned))
        else {
            return;
        };
        let saved = services::try_save_config(&self.st, |cfg| {
            let lang = cfg.general.lang();
            if let Some(CloudTextConfiguration { target: CloudTextTarget::Bedrock { profile, .. }, .. }) =
                cfg.text_model.text_configurations_mut(lang).get_mut(&id)
            {
                *profile = name;
            }
        });
        self.note_save(saved.is_ok());
        self.cloud_text.test = TestState::Idle;
        cx.notify();
    }
}

fn form_input(p: &Palette, state: &Entity<InputState>) -> impl IntoElement {
    ui::text_input(p, state, None).form()
}

pub(crate) fn address_label(template: CloudTextTemplate) -> Tr {
    match template {
        CloudTextTemplate::Azure => Tr::ModelsEndpoint,
        CloudTextTemplate::Bedrock => Tr::ModelsRegion,
        CloudTextTemplate::Compat => Tr::ModelsBaseUrl,
    }
}

pub(crate) fn model_label(template: CloudTextTemplate) -> Tr {
    match template {
        CloudTextTemplate::Azure => Tr::ModelsDeployment,
        CloudTextTemplate::Bedrock => Tr::ModelsModelId,
        CloudTextTemplate::Compat => Tr::ModelsModel,
    }
}

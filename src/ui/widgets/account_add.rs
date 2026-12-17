use adw::prelude::{
    AdwDialogExt,
    NavigationPageExt,
};
use gettextrs::gettext;
use glib::Object;
use gtk::{
    glib,
    prelude::*,
    subclass::prelude::*,
    template_callbacks,
};
use imp::ActionType;

use super::utils::GlobalToast;
use crate::{
    client::{
        Account,
        account::ServerType,
        error::UserFacingError,
        jellyfin_client::{
            JELLYFIN_CLIENT,
            JellyfinClient,
        },
    },
    ui::models::SETTINGS,
    utils::spawn_tokio,
};
pub mod imp {

    use std::cell::{
        Cell,
        RefCell,
    };

    use adw::subclass::dialog::AdwDialogImpl;
    use glib::subclass::InitializingObject;
    use gtk::{
        CompositeTemplate,
        glib,
        prelude::*,
        subclass::prelude::*,
    };

    use crate::client::Account;

    #[derive(Default, Hash, Eq, PartialEq, Clone, Copy, glib::Enum, Debug)]
    #[repr(u32)]
    #[enum_type(name = "ActionType")]
    pub enum ActionType {
        Edit,
        SignIn,
        #[default]
        Add,
    }

    // Object holding the state
    #[derive(CompositeTemplate, Default, glib::Properties)]
    #[template(resource = "/moe/tsuna/tsukimi/ui/account.ui")]
    #[properties(wrapper_type = super::AccountWindow)]
    pub struct AccountWindow {
        #[template_child]
        pub servername_entry: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub server_entry: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub username_entry: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub password_entry: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub port_entry: TemplateChild<gtk::Entry>,
        #[template_child]
        pub toast: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub stack: TemplateChild<gtk::Stack>,

        #[template_child]
        pub nav: TemplateChild<adw::NavigationPage>,

        #[template_child]
        pub protocol: TemplateChild<gtk::DropDown>,
        #[template_child]
        pub server_type: TemplateChild<gtk::DropDown>,

        #[property(get, set, builder(ActionType::default()))]
        pub action_type: Cell<ActionType>,
        pub old_account: RefCell<Option<Account>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AccountWindow {
        const NAME: &'static str = "AccountWindow";
        type Type = super::AccountWindow;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_instance_callbacks();
            klass.install_action_async("account.add", None, |account, _, _| async move {
                account.add().await;
            });
        }

        fn instance_init(obj: &InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for AccountWindow {
        fn constructed(&self) {
            self.parent_constructed();
        }
    }

    impl WidgetImpl for AccountWindow {}
    impl AdwDialogImpl for AccountWindow {}
}

glib::wrapper! {
    pub struct AccountWindow(ObjectSubclass<imp::AccountWindow>)
    @extends gtk::Widget, adw::Dialog, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Root;
}

impl Default for AccountWindow {
    fn default() -> Self {
        Self::new()
    }
}

#[template_callbacks]
impl AccountWindow {
    pub fn new() -> Self {
        Object::builder().build()
    }

    pub fn edit(account: &Account, action: ActionType) -> Self {
        let dialog = Self::new();
        let imp = dialog.imp();
        let signing_in = action == ActionType::SignIn;
        imp.nav.set_title(&if signing_in {
            gettext("Sign in again")
        } else {
            gettext("Edit Server")
        });
        dialog.set_action_type(action);
        imp.old_account.replace(Some(account.clone()));
        imp.username_entry.set_text(&account.username);
        imp.servername_entry.set_text(&account.servername);
        let https = account.server.starts_with("https://");
        imp.protocol.set_selected(u32::from(https));
        imp.server_entry.set_text(
            account
                .server
                .split_once("://")
                .map_or(&account.server, |(_, host)| host),
        );
        imp.port_entry.set_text(&account.port);
        imp.server_type
            .set_selected(account.server_type.unwrap_or_default().index());
        if signing_in {
            imp.protocol.set_sensitive(false);
            imp.server_entry.set_sensitive(false);
            imp.servername_entry.set_sensitive(false);
            imp.username_entry.set_sensitive(false);
            imp.port_entry.set_sensitive(false);
            imp.server_type.set_sensitive(false);
        }
        dialog
    }

    pub fn reauthenticate(window: &crate::Window, account: &Account) {
        let dialog = Self::edit(account, ActionType::SignIn);
        dialog.present(Some(window));
        dialog.imp().password_entry.grab_focus();
    }

    #[template_callback]
    async fn on_password_entry_activated(&self) {
        self.add().await;
    }

    pub async fn add(&self) {
        let imp = self.imp();
        let mut servername = imp.servername_entry.text().to_string();
        let scheme = imp.protocol.selected();
        let protocol = if scheme == 0 { "http://" } else { "https://" };
        let server = imp.server_entry.text();
        let username = imp.username_entry.text();
        let password = imp.password_entry.text();
        let port = imp.port_entry.text();
        if server.is_empty() || username.is_empty() || port.is_empty() {
            imp.stack.toast(gettext("Fields must be filled in"));
            return;
        }

        imp.stack.set_visible_child_name("loading");

        let server = format!("{protocol}{server}");

        // Login attempts must never replace the active session's URL or reuse its headers.
        let client = std::sync::Arc::new(JellyfinClient::default());
        if client.header_change_url(&server, &port).is_err() {
            imp.stack.set_visible_child_name("entry");
            imp.stack.toast(gettext("Invalid server address"));
            return;
        }
        let un = username.to_string();
        imp.password_entry.set_text("");
        let login = client.clone();
        let res = match spawn_tokio(async move { login.login(&username, &password).await }).await {
            Ok(res) => res,
            Err(e) => {
                imp.stack.toast(e.to_user_facing());
                imp.stack.set_visible_child_name("entry");
                return;
            }
        };

        if servername.is_empty() {
            let res = match spawn_tokio(async move { client.get_server_info_public().await }).await
            {
                Ok(res) => res,
                Err(e) => {
                    imp.stack.toast(e.to_user_facing());
                    imp.stack.set_visible_child_name("entry");
                    return;
                }
            };

            servername = res.server_name;
        }

        let server_type = ServerType::from_index(imp.server_type.selected());

        let account = Account {
            servername,
            server,
            username: un,
            port: port.to_string(),
            user_id: res.user.id,
            access_token: res.access_token,
            server_type: Some(server_type),
        };

        let action_type = imp.action_type.get();

        let old = imp.old_account.borrow().clone();
        let active = old
            .as_ref()
            .is_some_and(|a| a.servername == JELLYFIN_CLIENT.session().account.servername);
        if SETTINGS.save_account(old, account.clone()).is_err() {
            imp.stack.set_visible_child_name("entry");
            imp.stack.toast(gettext(
                "Could not save account. Check the server name and credential storage.",
            ));
            return;
        }
        if active
            && JELLYFIN_CLIENT.init(&account).await.is_ok()
            && let Some(window) = self.root().and_downcast::<crate::Window>()
        {
            let _ = SETTINGS.set_preferred_server(&account.servername);
            window.reset();
        }
        let message = match action_type {
            ActionType::Edit => gettext("Server edited successfully"),
            ActionType::Add => gettext("Server added successfully"),
            ActionType::SignIn => gettext("Signed in"),
        };
        self.close_dialog(&message).await;
    }

    async fn close_dialog(&self, msg: &str) {
        self.imp().stack.set_visible_child_name("entry");
        self.close();
        let root = self.root();
        let window = root.and_downcast_ref::<super::window::Window>().unwrap();
        self.toast(msg);
        window.set_servers().await;
        window.set_nav_servers();
    }

    #[template_callback]
    fn on_server_entry_changed(&self, entry: &adw::EntryRow) {
        let text = entry.text().to_string();

        let Some(url) = url::Url::parse(&text).ok() else {
            return;
        };

        // Prevent Gtk-WARNING **: Cannot begin irreversible action while in user action
        glib::idle_add_local_once(glib::clone!(
            #[weak(rename_to = obj)]
            self,
            move || {
                obj.parse_url(&url);
            }
        ));
    }

    fn parse_url(&self, url: &url::Url) {
        match url.scheme() {
            "http" => {
                self.imp().protocol.set_selected(0);
            }
            "https" => {
                self.imp().protocol.set_selected(1);
                if url.port().is_none() {
                    self.imp().port_entry.set_text("443");
                }
            }
            _ => {}
        }

        if let Some(port) = url.port() {
            self.imp().port_entry.set_text(&port.to_string());
        }

        if let Some(host) = url.host_str() {
            self.imp().server_entry.set_text(host);
            self.imp().server_entry.set_position(-1);
        }
    }
}

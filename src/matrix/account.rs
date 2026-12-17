//! Account-level settings: profile, sessions (devices), ignored users and
//! push-rule backed notification settings.

use anyhow::{Context as _, Result, anyhow};
use matrix_sdk::{
    notification_settings::RoomNotificationMode,
    ruma::{
        OwnedDeviceId, OwnedUserId, UserId,
        api::client::uiaa::{AuthData, MatrixUserIdentifier, Password, UserIdentifier},
        events::ignored_user_list::IgnoredUserListEventContent,
    },
};

use super::{MatrixService, types::*};

impl MatrixService {
    pub async fn own_profile(&self) -> Result<Profile> {
        let user_id = self.client.user_id().context("not logged in")?.to_owned();
        let account = self.client.account();
        let display_name = account.get_display_name().await.ok().flatten();
        let avatar = account.get_avatar_url().await.ok().flatten();
        Ok(Profile { user_id, display_name, avatar })
    }

    pub async fn set_display_name(&self, name: String) -> Result<()> {
        self.client.account().set_display_name(Some(name.trim())).await?;
        if let Ok(p) = self.own_profile().await {
            self.emit(MatrixEvent::ProfileChanged(p));
        }
        Ok(())
    }

    pub async fn set_avatar(&self, path: std::path::PathBuf) -> Result<()> {
        let data = tokio::fs::read(&path).await.context("画像を読み込めません")?;
        let mime = mime_guess::from_path(&path).first_or_octet_stream();
        if mime.type_() != mime::IMAGE {
            return Err(anyhow!("画像ファイルを選んでください"));
        }
        self.client.account().upload_avatar(&mime, data).await?;
        if let Ok(p) = self.own_profile().await {
            self.emit(MatrixEvent::ProfileChanged(p));
        }
        Ok(())
    }

    pub async fn ignored_users(&self) -> Vec<OwnedUserId> {
        match self.client.account().account_data::<IgnoredUserListEventContent>().await {
            Ok(Some(raw)) => raw
                .deserialize()
                .map(|c| c.ignored_users.keys().cloned().collect())
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    pub async fn ignore_user(&self, user: String) -> Result<()> {
        let user = UserId::parse(user.trim()).map_err(|_| anyhow!("ユーザーIDの形式が正しくありません"))?;
        self.client.account().ignore_user(&user).await?;
        self.emit(MatrixEvent::IgnoredUsers(self.ignored_users().await));
        Ok(())
    }

    pub async fn unignore_user(&self, user: OwnedUserId) -> Result<()> {
        self.client.account().unignore_user(&user).await?;
        self.emit(MatrixEvent::IgnoredUsers(self.ignored_users().await));
        Ok(())
    }

    pub async fn devices(&self) -> Result<Vec<DeviceInfo>> {
        let response = self.client.devices().await?;
        let own_user = self.client.user_id().context("not logged in")?.to_owned();
        let current = self.client.device_id().map(ToOwned::to_owned);
        let enc = self.client.encryption();
        let mut out = Vec::new();
        for d in response.devices {
            let verified = matches!(
                enc.get_device(&own_user, &d.device_id).await,
                Ok(Some(dev)) if dev.is_cross_signed_by_owner()
            );
            out.push(DeviceInfo {
                is_current: current.as_ref() == Some(&d.device_id),
                device_id: d.device_id.to_string(),
                display_name: d.display_name,
                last_seen_ip: d.last_seen_ip,
                last_seen_ts: d.last_seen_ts.map(|t| t.0.into()),
                verified,
            });
        }
        out.sort_by(|a, b| b.is_current.cmp(&a.is_current).then(b.last_seen_ts.cmp(&a.last_seen_ts)));
        Ok(out)
    }

    pub async fn rename_device(&self, device_id: String, name: String) -> Result<()> {
        let id: OwnedDeviceId = device_id.as_str().into();
        self.client.rename_device(&id, name.trim()).await?;
        Ok(())
    }

    /// Delete (sign out) other sessions. Needs the password for UIA.
    pub async fn delete_devices(&self, device_ids: Vec<String>, password: zeroize::Zeroizing<String>) -> Result<()> {
        let ids: Vec<OwnedDeviceId> = device_ids.iter().map(|d| d.as_str().into()).collect();
        let user_id = self.client.user_id().context("not logged in")?.to_owned();
        if let Err(err) = self.client.delete_devices(&ids, None).await {
            let Some(info) = err.as_uiaa_response() else {
                return Err(err.into());
            };
            let mut pw = Password::new(
                    UserIdentifier::Matrix(MatrixUserIdentifier::new(user_id.to_string())),
                    password.to_string(),
                );
            pw.session = info.session.clone();
            self.client.delete_devices(&ids, Some(AuthData::Password(pw))).await?;
        }
        Ok(())
    }

    /// "Mentions only": default notification mode for group and 1:1 rooms.
    pub async fn set_mentions_only(&self, mentions_only: bool) -> Result<()> {
        let settings = self.client.notification_settings().await;
        let mode = if mentions_only {
            RoomNotificationMode::MentionsAndKeywordsOnly
        } else {
            RoomNotificationMode::AllMessages
        };
        for (is_encrypted, is_one_to_one) in [(true, true), (true, false), (false, true), (false, false)] {
            settings
                .set_default_room_notification_mode(is_encrypted.into(), is_one_to_one.into(), mode)
                .await?;
        }
        Ok(())
    }

    pub async fn keywords(&self) -> Vec<String> {
        let settings = self.client.notification_settings().await;
        settings.enabled_keywords().await.into_iter().collect()
    }

    pub async fn add_keyword(&self, keyword: String) -> Result<()> {
        let kw = keyword.trim().to_owned();
        if kw.is_empty() {
            return Ok(());
        }
        self.client.notification_settings().await.add_keyword(kw).await?;
        Ok(())
    }

    pub async fn remove_keyword(&self, keyword: String) -> Result<()> {
        self.client.notification_settings().await.remove_keyword(&keyword).await?;
        Ok(())
    }

    pub async fn server_versions(&self) -> Vec<String> {
        match self.client.server_versions().await {
            Ok(v) => v.iter().map(|v| format!("{v:?}")).collect(),
            Err(_) => vec![],
        }
    }
}

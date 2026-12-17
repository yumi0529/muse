//! End-to-end encryption: status, recovery key, key backup, identity reset
//! and interactive (emoji / SAS) verification.

use std::collections::HashMap;

use anyhow::{Context as _, Result, anyhow};
use futures::StreamExt as _;
use matrix_sdk::{
    encryption::{
        backups::BackupState,
        recovery::RecoveryState,
        verification::{SasState, SasVerification, Verification, VerificationRequest, VerificationRequestState},
    },
    ruma::{
        OwnedUserId, UserId,
        api::client::uiaa::{AuthData, MatrixUserIdentifier, Password, UserIdentifier},
        events::{
            key::verification::request::ToDeviceKeyVerificationRequestEvent,
            room::message::{MessageType, OriginalSyncRoomMessageEvent},
        },
    },
};
use tokio::sync::Mutex;

use super::{MatrixService, types::*};

#[derive(Default)]
pub struct VerificationRegistry {
    requests: Mutex<HashMap<String, VerificationRequest>>,
    sas: Mutex<HashMap<String, SasVerification>>,
}

pub(super) fn install_verification_handlers(service: &MatrixService) {
    let me = service.clone();
    service.client.add_event_handler(move |ev: ToDeviceKeyVerificationRequestEvent| {
        let me = me.clone();
        async move {
            let Some(request) = me
                .client
                .encryption()
                .get_verification_request(&ev.sender, ev.content.transaction_id.as_str())
                .await
            else {
                return;
            };
            me.track_incoming(request).await;
        }
    });

    let me = service.clone();
    service.client.add_event_handler(move |ev: OriginalSyncRoomMessageEvent| {
        let me = me.clone();
        async move {
            if let MessageType::VerificationRequest(_) = &ev.content.msgtype {
                if me.is_own_user(&ev.sender) {
                    return;
                }
                let Some(request) = me
                    .client
                    .encryption()
                    .get_verification_request(&ev.sender, ev.event_id.as_str())
                    .await
                else {
                    return;
                };
                me.track_incoming(request).await;
            }
        }
    });
}

impl MatrixService {
    async fn track_incoming(&self, request: VerificationRequest) {
        let flow_id = request.flow_id().to_owned();
        let user = request.other_user_id().to_owned();
        let own_user = request.is_self_verification();
        self.verifications.requests.lock().await.insert(flow_id.clone(), request.clone());
        self.emit(MatrixEvent::Verification(VerificationUpdate {
            flow_id: flow_id.clone(),
            user_id: user.clone(),
            phase: VerificationPhase::Requested { from: user.to_string(), own_user },
        }));
        self.watch_request(request);
    }

    /// Follow a verification request until SAS starts, then follow the SAS.
    fn watch_request(&self, request: VerificationRequest) {
        let me = self.clone();
        tokio::spawn(async move {
            let flow_id = request.flow_id().to_owned();
            let user = request.other_user_id().to_owned();
            let mut changes = request.changes();
            while let Some(state) = changes.next().await {
                match state {
                    VerificationRequestState::Ready { .. } => {
                        // Whoever gets here first starts SAS; if the other side
                        // already did, we pick it up in `Transitioned`.
                        if request.we_started() {
                            match request.start_sas().await {
                                Ok(Some(sas)) => {
                                    me.watch_sas(flow_id.clone(), user.clone(), sas);
                                    break;
                                }
                                Ok(None) => {}
                                Err(err) => tracing::warn!("could not start SAS: {err}"),
                            }
                        }
                    }
                    VerificationRequestState::Transitioned { verification, .. } => {
                        if let Verification::SasV1(sas) = verification {
                            if !sas.we_started() {
                                let _ = sas.accept().await;
                            }
                            me.watch_sas(flow_id.clone(), user.clone(), sas);
                        }
                        break;
                    }
                    VerificationRequestState::Done => {
                        me.emit(MatrixEvent::Verification(VerificationUpdate {
                            flow_id: flow_id.clone(),
                            user_id: user.clone(),
                            phase: VerificationPhase::Done,
                        }));
                        break;
                    }
                    VerificationRequestState::Cancelled(info) => {
                        me.emit(MatrixEvent::Verification(VerificationUpdate {
                            flow_id: flow_id.clone(),
                            user_id: user.clone(),
                            phase: VerificationPhase::Cancelled(info.reason().to_owned()),
                        }));
                        break;
                    }
                    _ => {}
                }
            }
        });
    }

    fn watch_sas(&self, flow_id: String, user: OwnedUserId, sas: SasVerification) {
        let me = self.clone();
        tokio::spawn(async move {
            me.verifications.sas.lock().await.insert(flow_id.clone(), sas.clone());
            let mut changes = sas.changes();
            while let Some(state) = changes.next().await {
                let phase = match state {
                    SasState::KeysExchanged { emojis, .. } => {
                        let Some(emojis) = emojis else {
                            let _ = sas.cancel().await;
                            continue;
                        };
                        VerificationPhase::Emojis(
                            emojis
                                .emojis
                                .iter()
                                .map(|e| VerificationEmoji {
                                    symbol: e.symbol.to_owned(),
                                    description: e.description.to_owned(),
                                })
                                .collect(),
                        )
                    }
                    SasState::Done { .. } => VerificationPhase::Done,
                    SasState::Cancelled(info) => VerificationPhase::Cancelled(info.reason().to_owned()),
                    _ => continue,
                };
                let finished = matches!(phase, VerificationPhase::Done | VerificationPhase::Cancelled(_));
                me.emit(MatrixEvent::Verification(VerificationUpdate {
                    flow_id: flow_id.clone(),
                    user_id: user.clone(),
                    phase,
                }));
                if finished {
                    me.emit(MatrixEvent::EncryptionChanged);
                    break;
                }
            }
        });
    }

    /// Start verifying this device with another of our own devices.
    pub async fn request_self_verification(&self) -> Result<String> {
        let own = self.client.user_id().context("not logged in")?.to_owned();
        let identity = self
            .client
            .encryption()
            .request_user_identity(&own)
            .await?
            .ok_or_else(|| anyhow!("このアカウントにはクロス署名アイデンティティがありません"))?;
        let request = identity.request_verification().await?;
        let flow_id = request.flow_id().to_owned();
        self.verifications.requests.lock().await.insert(flow_id.clone(), request.clone());
        self.emit(MatrixEvent::Verification(VerificationUpdate {
            flow_id: flow_id.clone(),
            user_id: own,
            phase: VerificationPhase::Waiting,
        }));
        self.watch_request(request);
        Ok(flow_id)
    }

    /// Verify another user (in a DM / room).
    pub async fn request_user_verification(&self, user: OwnedUserId) -> Result<String> {
        let identity = self
            .client
            .encryption()
            .request_user_identity(&user)
            .await?
            .ok_or_else(|| anyhow!("このユーザーは暗号化アイデンティティを公開していません"))?;
        let request = identity.request_verification().await?;
        let flow_id = request.flow_id().to_owned();
        self.verifications.requests.lock().await.insert(flow_id.clone(), request.clone());
        self.emit(MatrixEvent::Verification(VerificationUpdate {
            flow_id: flow_id.clone(),
            user_id: user,
            phase: VerificationPhase::Waiting,
        }));
        self.watch_request(request);
        Ok(flow_id)
    }

    pub async fn accept_verification(&self, flow_id: String) -> Result<()> {
        let request = self.verifications.requests.lock().await.get(&flow_id).cloned();
        let request = request.context("verification request not found")?;
        request.accept().await?;
        Ok(())
    }

    pub async fn confirm_sas(&self, flow_id: String, matches: bool) -> Result<()> {
        let sas = self.verifications.sas.lock().await.get(&flow_id).cloned();
        let sas = sas.context("verification not found")?;
        if matches {
            sas.confirm().await?;
        } else {
            sas.mismatch().await?;
        }
        Ok(())
    }

    pub async fn cancel_verification(&self, flow_id: String) -> Result<()> {
        if let Some(sas) = self.verifications.sas.lock().await.remove(&flow_id) {
            let _ = sas.cancel().await;
        }
        if let Some(request) = self.verifications.requests.lock().await.remove(&flow_id) {
            let _ = request.cancel().await;
        }
        Ok(())
    }

    pub async fn encryption_status(&self) -> EncryptionStatus {
        let enc = self.client.encryption();
        let device_verified = match (self.client.user_id(), self.client.device_id()) {
            (Some(u), Some(d)) => matches!(enc.get_device(u, d).await, Ok(Some(dev)) if dev.is_cross_signed_by_owner()),
            _ => false,
        };
        let cross_signing_ready = enc.cross_signing_status().await.is_some_and(|s| s.is_complete());
        let recovery_state = enc.recovery().state();
        let backup_state = enc.backups().state();
        EncryptionStatus {
            device_verified,
            cross_signing_ready,
            recovery_enabled: matches!(recovery_state, RecoveryState::Enabled),
            recovery_state: match recovery_state {
                RecoveryState::Enabled => "有効".into(),
                RecoveryState::Disabled => "未設定".into(),
                RecoveryState::Incomplete => "未完了（このデバイスで復元が必要）".into(),
                _ => "確認中".into(),
            },
            backup_enabled: matches!(backup_state, BackupState::Enabled),
            backup_state: match backup_state {
                BackupState::Enabled => "有効".into(),
                BackupState::Unknown => "不明".into(),
                BackupState::Creating => "作成中".into(),
                BackupState::Enabling => "有効化中".into(),
                BackupState::Resuming => "再開中".into(),
                BackupState::Downloading => "ダウンロード中".into(),
                BackupState::Disabling => "無効化中".into(),
            },
        }
    }

    /// Use the recovery key once to restore secrets and backed-up room keys.
    /// The key is not stored anywhere.
    pub async fn recover(&self, key: zeroize::Zeroizing<String>) -> Result<()> {
        self.client
            .encryption()
            .recovery()
            .recover(key.trim())
            .await
            .map_err(|e| anyhow!("リカバリーキーで復元できませんでした: {e}"))?;
        self.emit(MatrixEvent::EncryptionChanged);
        Ok(())
    }

    /// Enable recovery (creates key backup + secret storage) and return the new
    /// recovery key for the user to write down. It is not stored by us.
    pub async fn enable_recovery(&self) -> Result<zeroize::Zeroizing<String>> {
        let key = self.client.encryption().recovery().enable().wait_for_backups_to_upload().await?;
        self.emit(MatrixEvent::EncryptionChanged);
        Ok(zeroize::Zeroizing::new(key))
    }

    /// Issue a new recovery key (the old one stops working).
    pub async fn reset_recovery_key(&self) -> Result<zeroize::Zeroizing<String>> {
        let key = self.client.encryption().recovery().reset_key().await?;
        self.emit(MatrixEvent::EncryptionChanged);
        Ok(zeroize::Zeroizing::new(key))
    }

    /// Reset the cryptographic identity. Requires the account password for UIA.
    pub async fn reset_identity(&self, password: zeroize::Zeroizing<String>) -> Result<zeroize::Zeroizing<String>> {
        let user_id = self.client.user_id().context("not logged in")?.to_owned();
        let recovery = self.client.encryption().recovery();
        if let Some(handle) = recovery.reset_identity().await? {
            use matrix_sdk::encryption::CrossSigningResetAuthType;
            match handle.auth_type() {
                CrossSigningResetAuthType::Uiaa(uiaa) => {
                    let mut pw = Password::new(
                        UserIdentifier::Matrix(MatrixUserIdentifier::new(user_id.to_string())),
                        password.to_string(),
                    );
                    pw.session = Some(uiaa.session().to_owned());
                    handle.reset(AuthData::Password(pw)).await?;
                }
                CrossSigningResetAuthType::OAuth(info) => {
                    return Err(anyhow!(
                        "このサーバーではブラウザでの承認が必要です: {}",
                        info.approval_url
                    ));
                }
            }
        }
        // A fresh identity needs a fresh recovery key and backup.
        let key = recovery.enable().await?;
        self.emit(MatrixEvent::EncryptionChanged);
        Ok(zeroize::Zeroizing::new(key))
    }

    pub async fn is_user_verified(&self, user: &UserId) -> bool {
        matches!(self.client.encryption().get_user_identity(user).await, Ok(Some(id)) if id.is_verified())
    }
}

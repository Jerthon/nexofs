//! Conversão DTO do Graph → modelo neutro (`nexofs-provider-api`).

use crate::dto::GraphDriveItem;
use crate::item_ref::{foreign_id, shortcut_id};
use nexofs_domain::RemoteItemId;
use nexofs_provider_api::{ItemKind, RemoteItem};

/// Drive de onde o item veio: o do usuário (ids do Graph sem mudança) ou o
/// de um grupo, alcançado por um atalho (ids levam o drive, ver `item_ref`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveContext<'a> {
    Own,
    Foreign(&'a str),
}

impl<'a> DriveContext<'a> {
    pub fn of(own_drive: &str, drive: &'a str) -> Self {
        if drive == own_drive {
            Self::Own
        } else {
            Self::Foreign(drive)
        }
    }

    fn qualify(self, id: &str) -> String {
        match self {
            Self::Own => id.to_string(),
            Self::Foreign(drive) => foreign_id(drive, id),
        }
    }
}

fn parse_rfc3339_to_unix(value: &Option<String>) -> Option<i64> {
    value
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp())
}

pub fn map_drive_item(item: GraphDriveItem, context: DriveContext<'_>) -> RemoteItem {
    // Só atalhos do drive do próprio usuário: o formato do id não tem como
    // apontar a entrada de um atalho guardado no drive de outra pessoa.
    let shortcut = match context {
        DriveContext::Own => item.remote_item.as_ref().and_then(|remote| {
            let drive = remote.parent_reference.as_ref()?.drive_id.as_deref()?;
            Some((shortcut_id(&item.id, drive, &remote.id), remote.folder.is_some()))
        }),
        DriveContext::Foreign(_) => None,
    };
    let (remote_item_id, is_folder) = match shortcut {
        Some(shortcut) => shortcut,
        None => (context.qualify(&item.id), item.folder.is_some()),
    };
    let kind = if is_folder { ItemKind::Directory } else { ItemKind::File };

    // O Graph expõe duas noções de versão: `eTag` (metadados) e `cTag`
    // (conteúdo) — mapeadas 1:1 para `remote_version`/`remote_content_version`
    // (SPEC §6.2, PRD §11.3).
    RemoteItem {
        remote_item_id: RemoteItemId::from(remote_item_id),
        parent_remote_item_id: item
            .parent_reference
            .and_then(|p| p.id)
            .map(|id| RemoteItemId::from(context.qualify(&id))),
        name: item.name.unwrap_or_default(),
        kind,
        size_bytes: item.size.unwrap_or(0),
        mime_type: None,
        remote_version: item.etag,
        remote_content_version: item.ctag,
        remote_modified_at_unix: parse_rfc3339_to_unix(&item.last_modified_date_time),
        remote_created_at_unix: parse_rfc3339_to_unix(&item.created_date_time),
        provider_metadata_json: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item_ref::ItemRef;

    fn parse(json: serde_json::Value) -> GraphDriveItem {
        serde_json::from_value(json).unwrap()
    }

    // Formato observado num tenant real (OneDrive for Business): o atalho não
    // traz `folder` próprio, só dentro de `remoteItem`.
    #[test]
    fn a_group_shortcut_becomes_a_folder_addressing_the_group_drive() {
        let item = parse(serde_json::json!({
            "id": "01ATALHO",
            "name": "Projetos do grupo",
            "parentReference": { "id": "01RAIZ", "driveId": "meu-drive" },
            "remoteItem": {
                "id": "01ALVO",
                "folder": { "childCount": 3 },
                "parentReference": { "driveId": "b!grupo", "driveType": "documentLibrary" }
            }
        }));

        let mapped = map_drive_item(item, DriveContext::Own);

        assert_eq!(mapped.kind, ItemKind::Directory);
        let address = ItemRef::parse("meu-drive", mapped.remote_item_id.as_ref());
        assert_eq!((address.target.drive, address.target.item), ("b!grupo", "01ALVO"));
        assert_eq!((address.entry.drive, address.entry.item), ("meu-drive", "01ATALHO"));
        assert_eq!(mapped.parent_remote_item_id.as_ref().map(|id| id.as_ref()), Some("01RAIZ"));
    }

    #[test]
    fn items_listed_from_a_group_drive_carry_that_drive_in_their_ids() {
        let item = parse(serde_json::json!({
            "id": "01FILHO",
            "name": "relatorio.xlsx",
            "file": {},
            "parentReference": { "id": "01ALVO", "driveId": "b!grupo" }
        }));

        let mapped = map_drive_item(item, DriveContext::Foreign("b!grupo"));

        assert_eq!(mapped.kind, ItemKind::File);
        assert_eq!(mapped.remote_item_id.as_ref(), "b!grupo/01FILHO");
        assert_eq!(mapped.parent_remote_item_id.as_ref().map(|id| id.as_ref()), Some("b!grupo/01ALVO"));
    }
}

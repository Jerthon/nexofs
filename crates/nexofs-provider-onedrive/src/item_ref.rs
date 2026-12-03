//! Endereço `(drive, item)` de um item do Graph, codificado no `RemoteItemId`.
//!
//! O núcleo só guarda o `RemoteItemId` e manda, em cada pedido, o drive do
//! namespace. Para os itens do próprio drive do usuário o id é o do Graph,
//! sem mudança. Os atalhos "Adicionar atalho a Meus arquivos" e tudo que está
//! dentro deles moram na biblioteca de outro site, então levam o drive no
//! próprio id. Os ids do Graph não têm `/`, por isso ele serve de separador.

pub fn foreign_id(drive: &str, item: &str) -> String {
    format!("{drive}/{item}")
}

pub fn shortcut_id(entry: &str, drive: &str, item: &str) -> String {
    format!("{entry}/{drive}/{item}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Address<'a> {
    pub drive: &'a str,
    pub item: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemRef<'a> {
    /// Onde ficam o conteúdo e os filhos (num atalho, a pasta compartilhada).
    pub target: Address<'a>,
    /// O próprio item. Num atalho é a entrada no drive do usuário: renomear,
    /// mover ou apagar o atalho mexe só nela, nunca na pasta do grupo.
    pub entry: Address<'a>,
}

impl<'a> ItemRef<'a> {
    pub fn parse(own_drive: &'a str, id: &'a str) -> Self {
        let mut parts = id.splitn(3, '/');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(entry), Some(drive), Some(item)) => Self {
                target: Address { drive, item },
                entry: Address { drive: own_drive, item: entry },
            },
            (Some(drive), Some(item), None) => {
                let address = Address { drive, item };
                Self { target: address, entry: address }
            }
            _ => {
                let address = Address { drive: own_drive, item: id };
                Self { target: address, entry: address }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_ids_keep_the_graph_format_already_persisted() {
        let item = ItemRef::parse("meu-drive", "01ABC");
        assert_eq!(item.target, Address { drive: "meu-drive", item: "01ABC" });
        assert_eq!(item.entry, item.target);
    }

    #[test]
    fn items_inside_a_shortcut_point_to_the_group_drive() {
        let id = foreign_id("b!grupo", "01XYZ");
        let item = ItemRef::parse("meu-drive", &id);
        assert_eq!(item.target, Address { drive: "b!grupo", item: "01XYZ" });
        assert_eq!(item.entry, item.target);
    }

    #[test]
    fn a_shortcut_lists_the_group_folder_but_is_renamed_in_the_users_drive() {
        let id = shortcut_id("01ATALHO", "b!grupo", "01ALVO");
        let item = ItemRef::parse("meu-drive", &id);
        assert_eq!(item.target, Address { drive: "b!grupo", item: "01ALVO" });
        assert_eq!(item.entry, Address { drive: "meu-drive", item: "01ATALHO" });
    }

    #[test]
    fn personal_onedrive_ids_with_bang_are_not_mistaken_for_composites() {
        let item = ItemRef::parse("abc123", "ABC123!105");
        assert_eq!(item.target, Address { drive: "abc123", item: "ABC123!105" });
    }
}

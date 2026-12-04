-- Dois itens com o mesmo nome numa pasta do Google Drive viravam o conflito
-- "arquivo só local colidiu com um novo na nuvem" contra o outro item remoto,
-- sem nada local envolvido. Agora o segundo ganha um nome numerado; os
-- conflitos abertos assim não têm o que resolver.
UPDATE local_states
SET sync_state = CASE WHEN dirty_since IS NOT NULL THEN 'DIRTY' ELSE 'CLEAN' END, error_message = NULL
WHERE sync_state = 'CONFLICT' AND item_id IN (
    SELECT c.item_id FROM conflicts c JOIN items i ON i.item_id = c.item_id
    WHERE c.state = 'OPEN' AND c.conflict_type = 'LOCAL_ONLY_REMOTE_COLLISION' AND i.remote_item_id IS NOT NULL
);

UPDATE conflicts
SET state = 'RESOLVED', resolved_at = CAST(strftime('%s', 'now') AS INTEGER)
WHERE state = 'OPEN' AND conflict_type = 'LOCAL_ONLY_REMOTE_COLLISION'
  AND item_id IN (SELECT item_id FROM items WHERE remote_item_id IS NOT NULL);

-- O tipo MIME não era guardado, e sem ele o núcleo não sabe quais arquivos do
-- Google só abrem no editor online. Relistar as pastas do Google Drive grava
-- o tipo e traz os itens de nome repetido que tinham ficado de fora. Pastas
-- com operações locais na fila ficam como estão: relistar desfaria no índice
-- um rename ou move ainda não enviado.
UPDATE items SET children_state = 'UNKNOWN'
WHERE item_type = 'DIRECTORY' AND children_state IN ('LOADED', 'LOADED_UNTRACKED')
  AND namespace_id IN (
    SELECT n.namespace_id FROM namespaces n JOIN accounts a ON a.account_id = n.account_id
    WHERE a.provider_id = 'googledrive'
  )
  AND NOT EXISTS (
    SELECT 1 FROM items child JOIN operations o ON o.item_id = child.item_id
    WHERE child.parent_item_id = items.item_id AND o.state NOT IN ('COMPLETED', 'CANCELLED', 'FAILED_PERMANENT')
  );

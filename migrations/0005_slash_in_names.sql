-- O Google Drive aceita '/' em nomes, mas o kernel recusa com EIO a entrada
-- de readdir que o contenha e corta a listagem da pasta ali. O adaptador
-- agora troca '/' por '／' (U+FF0F); os itens já indexados com a barra só
-- seriam relidos se mudassem na nuvem, então o nome é corrigido aqui.
UPDATE items
SET name = replace(name, '/', '／'), normalized_name = replace(normalized_name, '/', '／')
WHERE instr(name, '/') > 0
  AND NOT EXISTS (
    SELECT 1 FROM items sibling
    WHERE sibling.namespace_id = items.namespace_id
      AND sibling.parent_item_id IS items.parent_item_id
      AND sibling.normalized_name = replace(items.normalized_name, '/', '／')
      AND sibling.remote_state <> 'DELETED'
  );

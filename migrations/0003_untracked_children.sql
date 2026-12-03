-- Pastas que o delta do provedor não acompanha (conteúdo de atalhos do
-- OneDrive para pastas de grupos) são relidas quando a última listagem fica
-- velha; `children_listed_at` guarda quando ela aconteceu.
ALTER TABLE items ADD COLUMN children_listed_at INTEGER;

-- As raízes já listadas foram listadas sem os atalhos "Adicionar atalho a
-- Meus arquivos", que o Graph só devolve com um cabeçalho novo. Relistar uma
-- vez faz eles aparecerem; o resto do índice continua valendo.
UPDATE items SET children_state = 'UNKNOWN'
WHERE parent_item_id IS NULL AND remote_item_id IS NULL AND children_state = 'LOADED';

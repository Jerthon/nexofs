-- Com foreign_keys ligado, apagar uma linha "pai" procura as filhas pela
-- coluna que a referencia; sem um índice que comece por ela, isso é uma
-- varredura completa por linha apagada. Em `items.parent_item_id` o custo
-- era quadrático: excluir uma conta com ~200 mil itens levava horas e
-- travava a única conexão do daemon (login de outra conta ficava na fila).
CREATE INDEX IF NOT EXISTS idx_items_parent_item ON items(parent_item_id);
CREATE INDEX IF NOT EXISTS idx_operations_item ON operations(item_id);
CREATE INDEX IF NOT EXISTS idx_operations_namespace ON operations(namespace_id);
CREATE INDEX IF NOT EXISTS idx_conflicts_item ON conflicts(item_id);
CREATE INDEX IF NOT EXISTS idx_conflicts_namespace ON conflicts(namespace_id);
CREATE INDEX IF NOT EXISTS idx_inode_map_item ON inode_map(item_id);
CREATE INDEX IF NOT EXISTS idx_ignore_rules_namespace ON ignore_rules(namespace_id);
CREATE INDEX IF NOT EXISTS idx_ignore_rules_root_item ON ignore_rules(root_item_id);

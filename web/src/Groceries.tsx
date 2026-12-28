import React, { useMemo, useState } from 'react';
import type { GroceryItem, RunCommand } from './types';

interface Props {
  groceries: GroceryItem[];
  revision: number;
  runCommand: RunCommand;
}

export function Groceries({ groceries, revision, runCommand }: Props) {
  // Direct grocery form
  const [itemName, setItemName] = useState('');
  const [itemQty, setItemQty] = useState('');
  const [addingItem, setAddingItem] = useState(false);
  const [busyItemIds, setBusyItemIds] = useState<Set<string>>(new Set());

  const handleAddGrocery = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmedName = itemName.trim();
    if (!trimmedName) return;
    setAddingItem(true);
    const args: Record<string, unknown> = { name: trimmedName };
    if (itemQty.trim()) {
      args.quantity = itemQty.trim();
    }
    const receipt = await runCommand('groceries.add', args);
    setAddingItem(false);
    if (receipt && (receipt.status === 'ok' || receipt.status === 'already_on_list')) {
      setItemName('');
      setItemQty('');
    }
  };

  const handleSetChecked = async (item: GroceryItem, checked: boolean) => {
    setBusyItemIds((prev) => new Set(prev).add(item.id));
    await runCommand('groceries.set_checked', { id: item.id, checked });
    setBusyItemIds((prev) => {
      const next = new Set(prev);
      next.delete(item.id);
      return next;
    });
  };

  const openItems = useMemo(() => groceries.filter((g) => !g.checked), [groceries]);
  const completedItems = useMemo(() => groceries.filter((g) => g.checked), [groceries]);

  return (
    <section className="card" data-testid="groceries-section">
      <div className="section-header">
        <h2>Shared Groceries</h2>
        <span className="pill pill-muted" data-testid="groceries-count">
          {openItems.length} open · rev {revision}
        </span>
      </div>

      <form
        className="add-grocery-form"
        onSubmit={handleAddGrocery}
        data-testid="grocery-add-form"
      >
        <input
          type="text"
          className="input"
          placeholder="Add item (e.g., Coffee)"
          value={itemName}
          onChange={(e) => setItemName(e.target.value)}
          disabled={addingItem}
          aria-label="Grocery item name"
          data-testid="grocery-name-input"
        />
        <input
          type="text"
          className="input input-qty"
          placeholder="Qty (optional)"
          value={itemQty}
          onChange={(e) => setItemQty(e.target.value)}
          disabled={addingItem}
          aria-label="Quantity"
          data-testid="grocery-qty-input"
        />
        <button
          type="submit"
          className="btn btn-primary"
          disabled={addingItem || !itemName.trim()}
          data-testid="grocery-add-btn"
        >
          {addingItem ? 'Adding…' : 'Add'}
        </button>
      </form>

      {openItems.length === 0 ? (
        <p className="empty-hint" data-testid="groceries-empty">
          The grocery list is empty. Add an item above or ask Jarvis.
        </p>
      ) : (
        <ul className="grocery-list" data-testid="groceries-open-list">
          {openItems.map((item) => {
            const busy = busyItemIds.has(item.id);
            return (
              <li
                key={item.id}
                className="grocery-row"
                data-testid="grocery-open-item"
                data-item-id={item.id}
              >
                <button
                  type="button"
                  className="grocery-check-target"
                  disabled={busy}
                  onClick={() => void handleSetChecked(item, true)}
                  aria-label={`Check off ${item.name}`}
                  data-testid="grocery-check-btn"
                >
                  <span className="checkbox-circle" aria-hidden="true" />
                  <span className="grocery-name">{item.name}</span>
                  {item.quantity && (
                    <span className="grocery-qty">{item.quantity}</span>
                  )}
                </button>
              </li>
            );
          })}
        </ul>
      )}

      {completedItems.length > 0 && (
        <div className="completed-section">
          <h3 className="subsection-title">Completed ({completedItems.length})</h3>
          <ul className="grocery-list grocery-list-completed" data-testid="groceries-completed-list">
            {completedItems.map((item) => {
              const busy = busyItemIds.has(item.id);
              return (
                <li
                  key={item.id}
                  className="grocery-row grocery-row-completed"
                  data-testid="grocery-completed-item"
                  data-item-id={item.id}
                >
                  <div className="grocery-completed-info">
                    <span className="grocery-name-done">{item.name}</span>
                    {item.quantity && (
                      <span className="grocery-qty">{item.quantity}</span>
                    )}
                  </div>
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    disabled={busy}
                    onClick={() => void handleSetChecked(item, false)}
                    data-testid="grocery-restore-btn"
                  >
                    Restore
                  </button>
                </li>
              );
            })}
          </ul>
        </div>
      )}
    </section>
  );
}

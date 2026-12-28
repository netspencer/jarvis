import React, { useMemo, useState } from 'react';
import type { ReminderItem } from './types';

interface DueRemindersBannerProps {
  reminders: ReminderItem[];
  busyIds: Set<string>;
  onAcknowledge: (id: string) => void;
}

export const DueRemindersBanner: React.FC<DueRemindersBannerProps> = ({
  reminders,
  busyIds,
  onAcknowledge,
}) => {
  const dueReminders = useMemo(
    () => reminders.filter((r) => r.state === 'due'),
    [reminders],
  );

  if (dueReminders.length === 0) {
    return null;
  }

  return (
    <section
      className="due-banner"
      role="alert"
      aria-live="assertive"
      data-testid="due-reminders-banner"
    >
      <div className="due-banner-header">
        <span className="due-badge">Due Now</span>
        <strong>
          {dueReminders.length === 1
            ? '1 household reminder needs attention'
            : `${dueReminders.length} household reminders need attention`}
        </strong>
      </div>
      <ul className="due-list">
        {dueReminders.map((reminder) => (
          <li
            key={reminder.id}
            className="due-item"
            data-testid="due-reminder-item"
            data-reminder-id={reminder.id}
          >
            <div className="due-item-text">
              <span className="due-title">{reminder.title}</span>
              <span className="due-time">{reminder.due_local_display}</span>
            </div>
            <button
              type="button"
              className="btn btn-primary btn-sm"
              disabled={busyIds.has(reminder.id)}
              onClick={() => onAcknowledge(reminder.id)}
              data-testid="due-ack-btn"
            >
              {busyIds.has(reminder.id) ? 'Saving…' : 'Acknowledge'}
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
};

interface RemindersSectionProps {
  reminders: ReminderItem[];
  busyIds: Set<string>;
  creating: boolean;
  onCreate: (title: string, localDatetime: string) => Promise<boolean>;
  onAcknowledge: (id: string) => void;
  onCancel: (id: string) => void;
}

function defaultLocalDatetimeValue(): string {
  const d = new Date(Date.now() + 60 * 60 * 1000);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export const RemindersSection: React.FC<RemindersSectionProps> = ({
  reminders,
  busyIds,
  creating,
  onCreate,
  onAcknowledge,
  onCancel,
}) => {
  const [title, setTitle] = useState('');
  const [dateTime, setDateTime] = useState(defaultLocalDatetimeValue);
  const [showPast, setShowPast] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);

  const activeReminders = useMemo(() => {
    const active = reminders.filter((r) => r.state === 'due' || r.state === 'scheduled');
    return active.sort((a, b) => {
      if (a.state === 'due' && b.state !== 'due') return -1;
      if (b.state === 'due' && a.state !== 'due') return 1;
      return a.due_at_utc.localeCompare(b.due_at_utc);
    });
  }, [reminders]);

  const pastReminders = useMemo(
    () => reminders.filter((r) => r.state === 'acknowledged' || r.state === 'canceled'),
    [reminders],
  );

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = title.trim();
    if (!trimmed) {
      setFormError('Enter what to remember.');
      return;
    }
    if (!dateTime) {
      setFormError('Choose a date and time.');
      return;
    }
    setFormError(null);
    // Convert HTML datetime-local ("YYYY-MM-DDTHH:MM") to contract "YYYY-MM-DD HH:MM"
    const normalized = dateTime.replace('T', ' ').slice(0, 16);
    const ok = await onCreate(trimmed, normalized);
    if (ok) {
      setTitle('');
    }
  };

  return (
    <section className="card" data-testid="reminders-section">
      <div className="section-header">
        <h2>Household Reminders</h2>
        <span className="pill pill-muted">{activeReminders.length} active</span>
      </div>

      <form className="reminder-form" onSubmit={handleSubmit} data-testid="reminder-form">
        <div className="form-row">
          <input
            type="text"
            className="input"
            placeholder="Remind household (e.g., Take out trash)"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            disabled={creating}
            aria-label="Reminder title"
            data-testid="reminder-title-input"
          />
          <input
            type="datetime-local"
            className="input input-datetime"
            value={dateTime}
            onChange={(e) => setDateTime(e.target.value)}
            disabled={creating}
            aria-label="Reminder date and time"
            data-testid="reminder-datetime-input"
          />
          <button
            type="submit"
            className="btn btn-primary"
            disabled={creating}
            data-testid="reminder-create-btn"
          >
            {creating ? 'Adding…' : 'Set Reminder'}
          </button>
        </div>
        {formError && <p className="field-error">{formError}</p>}
      </form>

      {activeReminders.length === 0 ? (
        <p className="empty-hint" data-testid="reminders-empty">
          No upcoming household reminders.
        </p>
      ) : (
        <ul className="reminder-list" data-testid="reminders-active-list">
          {activeReminders.map((reminder) => {
            const busy = busyIds.has(reminder.id);
            return (
              <li
                key={reminder.id}
                className={`reminder-row ${reminder.state === 'due' ? 'reminder-row-due' : ''}`}
                data-testid="reminder-item"
                data-reminder-id={reminder.id}
                data-reminder-state={reminder.state}
              >
                <div className="reminder-info">
                  <div className="reminder-title-line">
                    <span className="reminder-title">{reminder.title}</span>
                    <span
                      className={`pill ${
                        reminder.state === 'due' ? 'pill-warn' : 'pill-info'
                      }`}
                    >
                      {reminder.state === 'due' ? 'Due' : 'Scheduled'}
                    </span>
                  </div>
                  <span className="reminder-meta">
                    {reminder.due_local_display} ({reminder.timezone})
                  </span>
                </div>
                <div className="reminder-actions">
                  {reminder.state === 'due' && (
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      disabled={busy}
                      onClick={() => onAcknowledge(reminder.id)}
                      data-testid="reminder-ack-btn"
                    >
                      Acknowledge
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn btn-ghost btn-sm"
                    disabled={busy}
                    onClick={() => onCancel(reminder.id)}
                    data-testid="reminder-cancel-btn"
                  >
                    Cancel
                  </button>
                </div>
              </li>
            );
          })}
        </ul>
      )}

      {pastReminders.length > 0 && (
        <div className="past-section">
          <button
            type="button"
            className="link-btn"
            onClick={() => setShowPast((v) => !v)}
            data-testid="toggle-past-reminders"
          >
            {showPast ? 'Hide' : 'Show'} past reminders ({pastReminders.length})
          </button>
          {showPast && (
            <ul className="reminder-list reminder-list-past" data-testid="reminders-past-list">
              {pastReminders.map((reminder) => (
                <li key={reminder.id} className="reminder-row reminder-row-past">
                  <div className="reminder-info">
                    <span className="reminder-title">{reminder.title}</span>
                    <span className="reminder-meta">
                      {reminder.due_local_display} · {reminder.state}
                    </span>
                  </div>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </section>
  );
};

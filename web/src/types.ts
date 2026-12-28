export interface ControllerAuthStatus {
  authenticated: boolean;
  device_id: string | null;
  device_name: string | null;
  role: 'controller' | null;
  profile: 'dev' | 'live';
  cloud_voice_enabled: boolean;
  vacuum_enabled: boolean;
  vacuum_control: boolean;
  vacuum_map: boolean;
  home_scene_name: string | null;
}

export interface PairResponse {
  device_id: string;
  device_name: string;
  role: 'controller';
}

export interface GroceryItem {
  id: string;
  name: string;
  quantity?: string | null;
  checked: boolean;
  created_at?: string;
  updated_at?: string;
}

export type ReminderState = 'scheduled' | 'due' | 'acknowledged' | 'canceled';

export interface ReminderItem {
  id: string;
  title: string;
  due_at_utc: string;
  timezone: string;
  due_local_display: string;
  state: ReminderState;
  created_at: string;
  updated_at: string;
}

export type DisplayCardType = 'blank' | 'test' | 'groceries';

export interface DisplayStatus {
  status: 'ready' | 'unavailable';
  label: string;
  session_id: string | null;
  session_expires_at: string | null;
  active_card: DisplayCardType;
  card_revision: number;
}

export interface UndoToken {
  receipt_id: string;
  item_id: string;
  expected_updated_at: string;
  action: 'remove_added' | 'restore_checked';
  previous_checked: boolean;
}

export type OperationName =
  | 'groceries.add'
  | 'groceries.set_checked'
  | 'groceries.undo'
  | 'display.show_groceries'
  | 'display.dismiss'
  | 'reminders.create'
  | 'reminders.acknowledge'
  | 'reminders.cancel'
  | 'vacuum.command'
  | 'vacuum.clean_room'
  | 'home.activate_scene';

export type RunCommand = (operation: OperationName, args: Record<string, unknown>) => Promise<OperationReceipt | null>;

export interface RoomLayout {
  has_model?: boolean;
  last_request?: { room_id: number; requested_at: string } | null;
  viewBox: string;
  revision: string;
  rooms: { id: number; name: string; path: string }[];
}

export interface SavedRoute {
  saved_at: number;
  revision: string;
  points: Tracking['points'];
}

export interface Tracking {
  revision: string;
  robot?: [number, number] | null;
  dock?: [number, number] | null;
  points: [number, number, boolean][];
}

export interface VacuumStatus {
  tracking?: Tracking;
  station?: 'idle' | 'washing_mop' | 'drying_mop' | 'emptying_dustbin' | 'unknown';
  observed_at?: number;
  state: 'cleaning' | 'docked' | 'idle' | 'paused' | 'returning' | 'error' | 'unavailable' | 'unknown';
  battery: number | null;
}

export type OperationStatus =
  | 'ok'
  | 'already_on_list'
  | 'display_unavailable'
  | 'display_unconfirmed'
  | 'conflict'
  | 'error';

export interface OperationReceipt {
  receipt_id: string;
  request_id: string;
  operation: OperationName | string;
  status: OperationStatus | string;
  message: string;
  revision?: number | null;
  item?: GroceryItem | null;
  reminder?: ReminderItem | null;
  undo_token?: UndoToken | null;
}

export interface Snapshot {
  revision: number;
  groceries: GroceryItem[];
  reminders: ReminderItem[];
  display: DisplayStatus;
  last_receipt: OperationReceipt | null;
}

export interface TurnTimingsMs {
  stt_ms?: number | null;
  agent_ms?: number | null;
  tts_ms?: number | null;
  total_ms?: number | null;
}

export interface TurnResponse {
  turn_id: string;
  status: 'completed' | 'interrupted' | 'canceled' | 'failed';
  transcript: string | null;
  response_text: string;
  receipts: OperationReceipt[];
  audio_available: boolean;
  audio_url: string | null;
  timings_ms?: TurnTimingsMs | null;
}

export interface StopTurnResponse {
  turn_id: string;
  status: string;
  receipts: OperationReceipt[];
}

export type ControllerWsServerMessage =
  | { type: 'snapshot'; data: Snapshot }
  | { type: 'groceries_updated'; revision: number; groceries: GroceryItem[] }
  | { type: 'reminders_updated'; reminders: ReminderItem[] }
  | { type: 'display_status'; display: DisplayStatus }
  | { type: 'revoked' }
  | { type: 'pong' };

export type ControllerWsClientMessage =
  | { type: 'request_snapshot' }
  | { type: 'ping' };

export interface DisplayAuthStatus {
  authenticated: boolean;
  device_id: string | null;
  device_name: string | null;
  role: 'display' | null;
}

export interface DisplayAuthResponse {
  device_id: string;
  device_name: string;
  role: 'display';
}

export interface TestCardResponse {
  test_token: string;
  label: string;
}

export interface EnableSessionResponse {
  session_id: string;
  expires_at: string;
  idle_timeout_seconds: number;
}

export interface DisplayGroceryItem {
  id: string;
  name: string;
  quantity?: string | null;
  checked: boolean;
}

export type DisplayWsServerMessage =
  | {
      type: 'display_state';
      session_id: string | null;
      session_expires_at: string | null;
      idle_timeout_seconds: number;
      card: DisplayCardType;
    }
  | {
      type: 'show_groceries';
      command_id: string;
      presentation_session_id: string;
      revision: number;
      deadline_ms: number;
      idle_timeout_seconds: number;
      items: DisplayGroceryItem[];
    }
  | {
      type: 'update_groceries';
      presentation_session_id: string;
      revision: number;
      items: DisplayGroceryItem[];
    }
  | {
      type: 'ack_confirmed';
      command_id: string;
      presentation_session_id: string;
    }
  | {
      type: 'blank';
      reason: 'dismissed' | 'session_expired' | 'unconfirmed' | 'session_ended' | string;
    }
  | { type: 'revoked' }
  | { type: 'pong' };

export type DisplayWsClientMessage =
  | {
      type: 'render_ack';
      command_id: string;
      presentation_session_id: string;
      revision: number;
    }
  | {
      type: 'client_blanked';
      reason: 'idle_timeout' | 'session_expired' | 'ack_timeout';
    }
  | { type: 'ping' };

export type WsConnectionState = 'connecting' | 'connected' | 'disconnected' | 'revoked';

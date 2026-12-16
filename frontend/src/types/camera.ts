export interface CameraInfo {
  id: string;
  name: string;
  address: string;
  onvif_port: number;
  username: string;
  password: string;
  stream_uri: string | null;
  manufacturer: string | null;
  model: string | null;
  created_at: string;
  updated_at: string;
}

export interface DiscoveredCamera {
  address: string;
  port: number;
  name: string | null;
  manufacturer: string | null;
  model: string | null;
  xaddrs: string[];
}

export interface ScanRange {
  start_ip: string;
  end_ip: string;
  port: number;
}

export interface FFmpegStatus {
  installed: boolean;
  install_command: string;
}

export interface PreviewSession {
  session_id: string;
  preview_url: string;
  stream_uri: string;
  has_audio: boolean | null;
  video_codec: string | null;
  audio_included: boolean;
  reused: boolean;
}

export type StreamType = "main" | "sub";

export type RestoreMode = "merge" | "overwrite";

export interface BackupResult {
  file_path: string;
  count: number;
}

export interface RestorePreview {
  file_path: string;
  exported_at: string | null;
  is_legacy_format: boolean;
  backup_count: number;
  current_count: number;
  merge_added: number;
  merge_updated: number;
  merge_kept: number;
  overwrite_removed: number;
  overwrite_loaded: number;
}

export interface RestoreResult {
  cameras: CameraInfo[];
  mode: RestoreMode;
  added: number;
  updated: number;
  removed: number;
  total: number;
}

(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Only the two kernel access options. The kernel still checks permissions;
   these options neither choose the mode nor permit filesystem writes. *)
Record access := { dev : bool; allow_other : bool }.
Definition restricted := {| dev := false; allow_other := false |}.
Definition initial (options : access) (foreground : bool) :=
  {| dev := dev options; allow_other := allow_other options || negb foreground |}.
Definition mount_options (saved : option access) (read_only : bool) :=
  (match saved with Some requested => requested | None => restricted end, read_only).

Theorem replacement_retains_initial_access options foreground mode :
  mount_options (Some (initial options foreground)) mode = (initial options foreground, mode).
Proof. reflexivity. Qed.

Theorem foreground_does_not_add_access : initial restricted true = restricted.
Proof. reflexivity. Qed.

Theorem named_attachments_keep_restricted_access mode :
  mount_options None mode = (restricted, mode).
Proof. reflexivity. Qed.

Print Assumptions replacement_retains_initial_access.
Print Assumptions foreground_does_not_add_access.
Print Assumptions named_attachments_keep_restricted_access.

(* The source label is display data; request mode and owner identity are
   resolved separately. Only the replacement for this root uses its label. *)
Definition mount_source {A} (default : A) (root : option A) :=
  match root with Some source => source | None => default end.

Theorem replacement_retains_root_source A (default configured : A) :
  mount_source default (Some configured) = configured.
Proof. reflexivity. Qed.

Theorem named_attachments_keep_default_source A (default : A) :
  mount_source default None = default.
Proof. reflexivity. Qed.

Print Assumptions replacement_retains_root_source.
Print Assumptions named_attachments_keep_default_source.

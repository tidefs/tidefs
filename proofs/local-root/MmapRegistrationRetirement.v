(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One inode's row. The open and last-close decisions are those of the
   unchanged adapter. Compare what the invalidation sink sees. *)
Definition old_row := option (bool * nat).
Definition erase_inactive (r : old_row) : option nat :=
  match r with Some (true, g) => Some g | _ => None end.
Definition old_deregister (r : old_row) : old_row :=
  match r with Some (_, g) => Some (false, g) | None => None end.
Definition old_notify (r : old_row) (g : nat) : bool * old_row :=
  match r with
  | Some (true, seen) => if seen <? g then (true, Some (true, g)) else (false, r)
  | _ => (false, r)
  end.
Definition notify (r : option nat) (g : nat) : bool * option nat :=
  match r with
  | Some seen => if seen <? g then (true, Some g) else (false, r)
  | None => (false, None)
  end.

Theorem last_close_drops_inactive_row r : erase_inactive (old_deregister r) = None.
Proof. destruct r as [[active seen]|]; reflexivity. Qed.

Theorem open_reestablishes_generation g : erase_inactive (Some (true, g)) = Some g.
Proof. reflexivity. Qed.

Theorem retirement_preserves_invalidation r g :
  let '(signal, updated) := old_notify r g in
  (signal, erase_inactive updated) = notify (erase_inactive r) g.
Proof. destruct r as [[[] seen]|]; simpl; try reflexivity. destruct (seen <? g); reflexivity. Qed.

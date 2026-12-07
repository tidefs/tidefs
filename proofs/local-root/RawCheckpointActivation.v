(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Require Import RawCheckpointWindow.

(* Old records can intersect the selected future window. Only the inventory
   is staged early. The member writer cannot enter that window until both
   selector copies confirm selection. The new epoch makes its initial bytes
   inert even if the new selector survives before the first append. *)
Definition writes c metadata window x :=
  covers metadata x \/ (overwrite_enabled c /\ covers window x).

Theorem no_predecessor_bytes_written_while_selectable held meta window c x :
  avoids held meta -> old_possible c -> writes c meta window x ->
  ~ exists old, In old held /\ covers old x.
Proof.
  intros A O [Meta|[Both _]].
  - now apply (reserve_preserves_predecessor held meta x).
  - unfold overwrite_enabled in Both. now subst c.
Qed.

Theorem window_never_overwrites_a_retained_lifetime held meta window c x :
  avoids held meta -> avoids held window -> writes c meta window x ->
  ~ exists live, In live held /\ covers live x.
Proof.
  intros M W [Meta|[_ Window]].
  - now apply (reserve_preserves_predecessor held meta x).
  - now apply (reserve_preserves_predecessor held window x).
Qed.

Theorem a_newly_selected_uncleared_window_does_not_replay_stale_bytes
    epoch old next birth :
  old < epoch -> ~ replayable epoch next old birth.
Proof. exact (aborted_or_replaced_window_is_not_replayed epoch old next birth). Qed.

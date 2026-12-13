(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive flush_result := Refused (errno : nat) | Unchanged | ChangedOrUnknown.

(* The owner may assert Unchanged only if its locked flush did not
   materialize any buffered file state. Other engines report unknown. *)
Definition owner_report (r : nat + bool) : flush_result :=
  match r with
  | inl error => Refused error
  | inr false => Unchanged
  | inr true => ChangedOrUnknown
  end.

Definition close (r : flush_result) (release_error : option nat)
    (dirty_owners : nat) : option nat * bool * bool * nat :=
  match r with
  | Refused error => (Some error, false, false, dirty_owners)
  | _ =>
    match release_error with
    | Some error => (Some error, false, false, dirty_owners)
    | None => (None, match r with Unchanged => false | _ => true end,
               true, dirty_owners)
    end
  end.

Theorem no_invalidation_only_for_unchanged r owners :
  close r None owners = (None, false, true, owners) -> r = Unchanged.
Proof. destruct r; simpl; congruence. Qed.

Theorem materialized_or_unknown_invalidates owners :
  close ChangedOrUnknown None owners = (None, true, true, owners).
Proof. reflexivity. Qed.

Theorem flush_error_takes_precedence error release owners :
  close (Refused error) release owners = (Some error, false, false, owners).
Proof. reflexivity. Qed.

Theorem close_preserves_dirty_owners r release owners :
  snd (close r release owners) = owners.
Proof. destruct r, release; reflexivity. Qed.

Print Assumptions no_invalidation_only_for_unchanged.
Print Assumptions materialized_or_unknown_invalidates.
Print Assumptions flush_error_takes_precedence.
Print Assumptions close_preserves_dirty_owners.

(* Joined close can drop the root's derived cache even when sync fails.
   Neither sibling credit nor the host reservation belongs to this carrier. *)
Definition joined_root_credit (joined : bool) (sync_error : option nat)
    (root_charge sibling_charge : nat) (host_slot : bool) :=
  (sync_error, (if joined then 0 else root_charge), sibling_charge, host_slot).

Theorem joined_close_returns_only_root_credit e root sibling slot :
  joined_root_credit true e root sibling slot = (e, 0, sibling, slot).
Proof. reflexivity. Qed.

Theorem pending_join_keeps_root_credit e root sibling slot :
  joined_root_credit false e root sibling slot = (e, root, sibling, slot).
Proof. reflexivity. Qed.

Print Assumptions joined_close_returns_only_root_credit.
Print Assumptions pending_join_keeps_root_credit.

(* After resolving the handle, both cleanup paths run before the reply.
   The daemon can remove the close owner's locks if its tracker is usable.
   The engine unlock is best-effort and does not change the reply. *)
Definition close_with_record_cleanup r release owners lock_error :=
  let '(close_error, invalidate, reconcile, retained) := close r release owners in
  (match close_error with Some _ => close_error | None => lock_error end,
   invalidate, reconcile, retained,
   match lock_error with None => true | Some _ => false end).

Theorem failed_flush_releases_record_locks error release owners :
  close_with_record_cleanup (Refused error) release owners None =
    (Some error, false, false, owners, true).
Proof. reflexivity. Qed.

Theorem failed_fallback_release_releases_record_locks error owners :
  close_with_record_cleanup Unchanged (Some error) owners None =
    (Some error, false, false, owners, true).
Proof. reflexivity. Qed.

Theorem record_cleanup_error_does_not_replace_flush_error error cleanup release owners :
  close_with_record_cleanup (Refused error) release owners (Some cleanup) =
    (Some error, false, false, owners, false).
Proof. reflexivity. Qed.

Print Assumptions failed_flush_releases_record_locks.
Print Assumptions failed_fallback_release_releases_record_locks.
Print Assumptions record_cleanup_error_does_not_replace_flush_error.

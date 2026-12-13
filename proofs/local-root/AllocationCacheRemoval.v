(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith.PeanoNat.

(* The live allocation map is derived. Retained roots use a separate map.
   Rollback can restore an inode without restoring its cache; a miss then
   takes the existing receipt-verification path. *)
Definition dispose (removed : bool) (inode : nat) (live : nat -> option nat) :=
  fun key => if removed && (inode =? key) then None else live key.

Theorem unlinked_but_retained_inode_keeps_map inode live :
  dispose false inode live inode = live inode.
Proof. reflexivity. Qed.

Theorem removed_inode_cannot_supply_cached_allocation inode live :
  dispose true inode live inode = None.
Proof. unfold dispose. now rewrite Nat.eqb_refl. Qed.

Theorem removing_an_inode_preserves_its_neighbors inode key live :
  inode <> key -> dispose true inode live key = live key.
Proof. intro H. unfold dispose. apply Nat.eqb_neq in H. now rewrite H. Qed.

Print Assumptions unlinked_but_retained_inode_keeps_map.
Print Assumptions removed_inode_cannot_supply_cached_allocation.
Print Assumptions removing_an_inode_preserves_its_neighbors.

(* The retained union is only a derived allocation map. A committed deletion
   without another retaining name drops it; no live inode map is changed. *)
Definition dispose_retained {A} committed another_name (cached : option A) :=
  if committed && negb another_name then None else cached.

Theorem uncommitted_root_removal_keeps_union A another_name (cached : option A) :
  dispose_retained false another_name cached = cached.
Proof. reflexivity. Qed.

Theorem remaining_root_name_keeps_union A committed (cached : option A) :
  dispose_retained committed true cached = cached.
Proof. now destruct committed. Qed.

Theorem committed_last_root_removal_drops_union A (cached : option A) :
  dispose_retained true false cached = None.
Proof. reflexivity. Qed.

Print Assumptions uncommitted_root_removal_keeps_union.
Print Assumptions remaining_root_name_keeps_union.
Print Assumptions committed_last_root_removal_drops_union.

(* The caller has either verified these rows using Pool receipts or obtained
   them from the successful receipt-producing write. Refusing retention does
   not discard that operation's verification or change its result. *)
Definition retain_live_rows {A} (admitted : bool) (verified : A) :=
  if admitted then Some verified else None.
Definition use_live_rows {A} (same_identity : bool) (cached : option A)
    (verify : option A) :=
  match cached with
  | Some rows => if same_identity then Some rows else verify
  | None => verify
  end.

Theorem no_live_rows_without_charge A (verified : A) :
  retain_live_rows false verified = None.
Proof. reflexivity. Qed.

Theorem refused_live_retention_uses_current_verification A (verified : A)
    (authority : option A) same_identity :
  use_live_rows same_identity (retain_live_rows false verified) authority = authority.
Proof. reflexivity. Qed.

Theorem changed_live_identity_uses_current_verification A (cached authority : option A) :
  use_live_rows false cached authority = authority.
Proof. now destruct cached. Qed.

Print Assumptions no_live_rows_without_charge.
Print Assumptions refused_live_retention_uses_current_verification.
Print Assumptions changed_live_identity_uses_current_verification.

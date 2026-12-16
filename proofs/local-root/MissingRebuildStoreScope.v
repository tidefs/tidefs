(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Bool.

(* Begin can activate the rebuild scope only after the actual Pool validates
   the survivor, exact topology, and receipt authority. This is the handle
   admission gate, not authority to bypass receipt validation or the kernel's
   namespace access mode. The live owner serializes the rebuild call. *)
Inductive Access := Writable | ReadOnly | RebuildOnly.

Record PoolScope := scope { access : Access; armed : bool }.

Definition begin (p : PoolScope) (validated : bool) : PoolScope :=
  match access p with
  | RebuildOnly => scope RebuildOnly (armed p || validated)
  | _ => p
  end.

Definition finish (p : PoolScope) := scope (access p) false.

Definition mutable_store (p : PoolScope) :=
  match access p with
  | Writable => true
  | _ => armed p
  end.

Definition namespace_write (p : PoolScope) :=
  match access p with Writable => true | _ => false end.

Definition coherent (p : PoolScope) := armed p = true -> access p = RebuildOnly.

Theorem no_readonly_handle_without_scope p :
  coherent p -> access p = ReadOnly -> mutable_store p = false.
Proof. unfold coherent. destruct p as [[] []]; cbn; intuition discriminate. Qed.

Theorem validated_rebuild_stages_roots_without_writable_namespace :
  let p := begin (scope RebuildOnly false) true in
  mutable_store p = true /\ namespace_write p = false.
Proof. split; reflexivity. Qed.

Theorem refused_rebuild_cannot_stage_roots :
  mutable_store (begin (scope RebuildOnly false) false) = false.
Proof. reflexivity. Qed.

Theorem ending_rebuild_revokes_store_handle p :
  access p = RebuildOnly -> mutable_store (finish p) = false.
Proof. destruct p as [[] []]; cbn; congruence. Qed.

Theorem ordinary_writable_handle_unchanged p :
  access p = Writable -> mutable_store p = true.
Proof. destruct p as [[] []]; cbn; congruence. Qed.

Print Assumptions no_readonly_handle_without_scope.
Print Assumptions validated_rebuild_stages_roots_without_writable_namespace.
Print Assumptions refused_rebuild_cannot_stage_roots.
Print Assumptions ending_rebuild_revokes_store_handle.
Print Assumptions ordinary_writable_handle_unchanged.


(* The caller holds the same exclusive rebuild turn from quoting the
   selected grants/claim to testing both member tails and writing labels.
   Compatibility stores provide no raw quote. Raw fresh selection must
   fund at least the existing nonzero floor and the provided admission
   minimum. Finishing already selected labels is never a new selection. *)
Inductive FinishAction := KeepPending | SelectSuccessor | FinishSelected.

Definition finish_action (selected : bool) (raw_credit : option nat) (demand : nat) : FinishAction :=
  if selected then FinishSelected else
    match raw_credit with
    | Some n => if Nat.leb (Nat.max 1 demand) n then SelectSuccessor else KeepPending
    | None => SelectSuccessor
    end.

Theorem unfunded_raw_credit_keeps_the_predecessor n demand :
  n < Nat.max 1 demand -> finish_action false (Some n) demand = KeepPending.
Proof. unfold finish_action. intros H. apply Nat.leb_gt in H. now rewrite H. Qed.

Theorem selecting_raw_successor_funds_minimum warm cold demand :
  finish_action false (Some (Nat.min warm cold)) demand = SelectSuccessor ->
  Nat.max 1 demand <= warm /\ Nat.max 1 demand <= cold.
Proof.
  unfold finish_action. destruct (Nat.leb (Nat.max 1 demand) (Nat.min warm cold)) eqn:E;
    [intros _; apply Nat.leb_le in E; now apply Nat.min_glb_iff in E | discriminate].
Qed.

Theorem finishing_a_selected_successor_is_not_new_selection credit demand :
  finish_action true credit demand = FinishSelected.
Proof. reflexivity. Qed.

Print Assumptions unfunded_raw_credit_keeps_the_predecessor.
Print Assumptions selecting_raw_successor_funds_minimum.
Print Assumptions finishing_a_selected_successor_is_not_new_selection.

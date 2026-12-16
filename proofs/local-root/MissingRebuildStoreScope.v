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


(* The closure and the stable rebuild identity are checked separately.
   Here the caller owns the single recovery turn. Some credit is the raw
   Data admission budget after the closure; None makes no raw-space claim.
   Finishing labels on an already selected successor is recovery, not a
   new topology selection, and cannot be refused by this check. *)
Inductive FinishAction := KeepPending | SelectSuccessor | FinishSelected.

Definition finish_action (selected : bool) (raw_credit : option nat) : FinishAction :=
  if selected then FinishSelected else
    match raw_credit with
    | Some O => KeepPending
    | _ => SelectSuccessor
    end.

Theorem zero_raw_credit_keeps_the_predecessor :
  finish_action false (Some 0) = KeepPending.
Proof. reflexivity. Qed.

Theorem selecting_raw_successor_requires_positive_credit n :
  finish_action false (Some n) = SelectSuccessor -> 0 < n.
Proof. destruct n; cbn; intros H; [discriminate H | apply Nat.lt_0_succ]. Qed.

Theorem finishing_a_selected_successor_is_not_new_selection credit :
  finish_action true credit = FinishSelected.
Proof. reflexivity. Qed.

Print Assumptions zero_raw_credit_keeps_the_predecessor.
Print Assumptions selecting_raw_successor_requires_positive_credit.
Print Assumptions finishing_a_selected_successor_is_not_new_selection.

(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool.

(* Adapter boundary for a bounded ordinary append: the kernel must hold
   the same whole member and exact predecessor. Existing storage models
   cover immutable graph edits and recovery of the receipt copies. These
   observations assume actual durable barriers and exact byte verification. *)
Record authority := {
  live_owner : bool;
  held_writer : bool;
  exact_predecessor : bool;
  reserved_credit : bool;
}.

Definition may_stage a := live_owner a && held_writer a &&
  exact_predecessor a && reserved_credit a.

Inductive media_result := Failed | Confirmed.
Inductive outcome := Unchanged | ReopenRequired | Acknowledged.

Definition may_select a prepared :=
  may_stage a && match prepared with Confirmed => true | Failed => false end.

Definition finish a prepared selected :=
  if may_stage a then
    match prepared, selected with
    | Confirmed, Confirmed => Acknowledged
    | _, _ => ReopenRequired
    end
  else Unchanged.

Theorem no_staging_without_held_exact_authority a : may_stage a = true ->
  live_owner a = true /\ held_writer a = true /\
  exact_predecessor a = true /\ reserved_credit a = true.
Proof. destruct a as [[] [] [] []]; cbn; intuition discriminate. Qed.

Theorem unconfirmed_dependencies_cannot_select a : may_select a Failed = false.
Proof. unfold may_select. now destruct (may_stage a). Qed.

Theorem successful_flush_requires_both_barriers a prepared selected :
  finish a prepared selected = Acknowledged ->
  may_stage a = true /\ prepared = Confirmed /\ selected = Confirmed.
Proof. unfold finish. destruct (may_stage a), prepared, selected; intuition discriminate. Qed.

Theorem failure_after_start_requires_reopen a prepared selected :
  may_stage a = true -> (prepared = Failed \/ selected = Failed) ->
  finish a prepared selected = ReopenRequired.
Proof. unfold finish. intros -> [-> | ->]; [reflexivity | now destruct prepared]. Qed.

Definition fence a := {| live_owner := false; held_writer := held_writer a;
  exact_predecessor := exact_predecessor a; reserved_credit := reserved_credit a |}.

Theorem fenced_owner_cannot_publish_again a prepared selected :
  finish (fence a) prepared selected = Unchanged.
Proof. reflexivity. Qed.

Print Assumptions no_staging_without_held_exact_authority.
Print Assumptions unconfirmed_dependencies_cannot_select.
Print Assumptions successful_flush_requires_both_barriers.
Print Assumptions failure_after_start_requires_reopen.
Print Assumptions fenced_owner_cannot_publish_again.

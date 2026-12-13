(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool Arith.PeanoNat Lists.List Lia.
Import ListNotations.

Module NativePendingAlias.
Record view := {
  names : nat -> option nat;
  inode : nat;
  links : nat;
  allocated : nat -> bool;
  data : list nat;
}.

(* checked means a complete, authenticated single-inode prefix, supported
   allocation and extent shape, and exact reserved staging credit. *)
Definition plan (old : view) (checked : bool) (target removed : nat)
                (acknowledged : list nat) : option view :=
  if checked && (target =? inode old) && (1 <? links old) then
    match names old removed with
    | Some found =>
        if found =? target then
          Some {| names := fun n => if n =? removed then None else names old n;
                  inode := inode old; links := pred (links old);
                  allocated := allocated old; data := acknowledged |}
        else None
    | None => None
    end
  else None.

Definition recover (old : view) (acknowledged : list nat)
                   (prepared : option view) (selected : bool) : view :=
  match prepared, selected with
  | Some next, true => next
  | _, _ => {| names := names old; inode := inode old; links := links old;
               allocated := allocated old; data := acknowledged |}
  end.

Theorem unqualified_never_stages old checked target removed acknowledged :
  (checked = false \/ target <> inode old \/ links old <= 1 \/
   names old removed <> Some target) ->
  plan old checked target removed acknowledged = None.
Proof.
  intro Bad. unfold plan.
  destruct (checked && (target =? inode old) && (1 <? links old)) eqn:Gate; [|reflexivity].
  apply andb_true_iff in Gate as [Gate Many].
  apply andb_true_iff in Gate as [Ready Target].
  apply Nat.eqb_eq in Target. apply Nat.ltb_lt in Many.
  destruct (names old removed) as [found|] eqn:Old; [|reflexivity].
  destruct (found =? target) eqn:Match; [|reflexivity].
  apply Nat.eqb_eq in Match.
  destruct Bad as [B | [B | [B | B]]]; try congruence.
  exfalso; exact ((proj1 (Nat.lt_nge _ _) Many) B).
Qed.

Theorem before_selection_keeps_ack_and_names old acknowledged prepared :
  let view := recover old acknowledged prepared false in
  names view = names old /\ inode view = inode old /\
  links view = links old /\ allocated view = allocated old /\ data view = acknowledged.
Proof. now destruct prepared. Qed.

Theorem selection_changes_only_one_edge_and_installs_ack
    old checked target removed acknowledged next :
  plan old checked target removed acknowledged = Some next ->
  let chosen := recover old acknowledged (Some next) true in
  data chosen = acknowledged /\ inode chosen = target /\
  allocated chosen = allocated old /\ S (links chosen) = links old /\
  0 < links chosen /\ names chosen removed = None /\
  (forall n, n <> removed -> names chosen n = names old n).
Proof.
  unfold plan. destruct (checked && (target =? inode old) && (1 <? links old))
    eqn:Gate; [|discriminate].
  apply andb_true_iff in Gate as [Gate Many].
  apply andb_true_iff in Gate as [_ Target].
  apply Nat.eqb_eq in Target. apply Nat.ltb_lt in Many.
  destruct (names old removed) as [found|]; [|discriminate].
  destruct (found =? target); [|discriminate].
  intro Selected. inversion Selected; subst; simpl. repeat split.
  - destruct (links old); [inversion Many|reflexivity].
  - destruct (links old) as [|[|n]]; simpl; lia.
  - now rewrite Nat.eqb_refl.
  - intros n Apart. apply Nat.eqb_neq in Apart. now rewrite Apart.
Qed.

Theorem only_combined_candidate_may_seal old checked target removed acknowledged candidate :
  let expected := plan old checked target removed acknowledged in
  (exists next, expected = Some next /\ candidate = next) ->
  plan old checked target removed acknowledged = Some candidate /\ data candidate = acknowledged.
Proof.
  cbv zeta. intros [next [Plan Same]]. subst next. split; [exact Plan|].
  pose proof (selection_changes_only_one_edge_and_installs_ack _ _ _ _ _ _ Plan) as [Bytes _].
  exact Bytes.
Qed.

Print Assumptions unqualified_never_stages.
Print Assumptions before_selection_keeps_ack_and_names.
Print Assumptions selection_changes_only_one_edge_and_installs_ack.
Print Assumptions only_combined_candidate_may_seal.
End NativePendingAlias.

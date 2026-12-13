(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool Arith.PeanoNat Lists.List.
Import ListNotations.

Module NativeLinkedCheckpoint.
Record view := {
  identity : nat;
  names : list nat;
  links : nat;
  stored : list nat;
  stamp : nat;
}.

(* The caller has checked the selected graph, one complete bounded extent,
   the selected head and its exact inode. The supplied bytes are the
   ordered overlay of that authenticated prefix, not caller write data. *)
Definition plan (old : view) (overlay : list nat) (latest : nat) :=
  {| identity := identity old; names := names old; links := links old;
     stored := overlay; stamp := latest |}.

Definition eligible (checked : bool) (old : view) :=
  checked && (0 <? links old).

Theorem no_unlinked_checkpoint checked old :
  links old = 0 -> eligible checked old = false.
Proof. intro H. unfold eligible. rewrite H. now destruct checked. Qed.

Theorem all_aliases_keep_one_identity old overlay latest :
  let next := plan old overlay latest in
  (forall n, In n (names next) <-> In n (names old)) /\
  identity next = identity old /\ links next = links old /\
  stored next = overlay /\ stamp next = latest.
Proof. simpl; tauto. Qed.

(* Before selection readers use the old graph plus the acknowledged
   prefix. A prepared checkpoint may not retire that prefix. Once selected,
   readers use the exact installed data even while the old head survives. *)
Definition read_bytes (selected : bool) (next : view) (overlay : list nat) :=
  if selected then stored next else overlay.
Definition may_retire (selected confirmed : bool) := selected && confirmed.

Theorem both_cuts_preserve_acknowledged_bytes old overlay latest selected :
  read_bytes selected (plan old overlay latest) overlay = overlay.
Proof. now destruct selected. Qed.

Theorem retire_only_after_confirmation selected confirmed :
  may_retire selected confirmed = true -> selected = true /\ confirmed = true.
Proof. apply andb_true_iff. Qed.

(* Equality stands for independent reconstruction and verified readback of
   every object and its receipt, with the exact selected predecessor. *)
Section Repair.
Variable exact : view -> view -> bool.
Hypothesis exact_sound : forall x y, exact x y = true -> x = y.
Definition repair checked old overlay latest candidate :=
  if eligible checked old && exact candidate (plan old overlay latest)
  then Some candidate else None.

Theorem repair_preserves_binding_and_payload checked old overlay latest candidate next :
  repair checked old overlay latest candidate = Some next ->
  eligible checked old = true /\ next = plan old overlay latest.
Proof.
  unfold repair.
  destruct (eligible checked old && exact candidate (plan old overlay latest))
    eqn:Bound; [|discriminate].
  intro H. inversion H; subst. apply andb_true_iff in Bound as [Ready Exact].
  split; [exact Ready|now apply exact_sound].
Qed.
End Repair.

Print Assumptions no_unlinked_checkpoint.
Print Assumptions all_aliases_keep_one_identity.
Print Assumptions both_cuts_preserve_acknowledged_bytes.
Print Assumptions retire_only_after_confirmation.
Print Assumptions repair_preserves_binding_and_payload.
End NativeLinkedCheckpoint.

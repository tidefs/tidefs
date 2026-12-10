From Stdlib Require Import List Bool.
Import ListNotations.

Definition may_readback (exact_owner : bool) (terminal : list (option bool)) :=
  exact_owner && forallb (fun status =>
    match status with Some true => true | _ => false end) terminal.

Theorem no_readback_for_failed_or_outstanding_member :
  forall owner results status,
    In status results -> status <> Some true -> may_readback owner results = false.
Proof.
  intros owner results status InResult NotSuccess.
  destruct (may_readback owner results) eqn:Ready; [|reflexivity].
  unfold may_readback in Ready. apply andb_true_iff in Ready as [_ All].
  rewrite forallb_forall in All. specialize (All status InResult).
  destruct status as [[|]|]; simpl in All; try discriminate; contradiction.
Qed.

Theorem no_readback_with_stale_owner : forall results,
  may_readback false results = false.
Proof. reflexivity. Qed.

Print Assumptions no_readback_for_failed_or_outstanding_member.
Print Assumptions no_readback_with_stale_owner.

From Coq Require Import Bool List Arith.
Import ListNotations.

(* The outer receipt supplies object/placement identity, length, epoch,
   policy and domain level, plus the ordered member/role/shard identities
   in the same epoch. These fields must agree before the writer may project
   them. Failure-domain keys do not follow from the device IDs. *)
Section Projection.
Context {Prefix Target Seal : Type}.

Record Replay := replay {
  prefix : Prefix;
  targets : list (Target * nat);
  capacity : nat;
  seed : nat;
  separates : bool;
  seal : Seal
}.

Record Stored := stored {
  labels : list nat;
  stored_capacity : nat;
  stored_seed : nat;
  stored_separates : bool;
  stored_seal : Seal
}.

Definition project r := stored (map snd (targets r)) (capacity r)
  (seed r) (separates r) (seal r).

Definition restore outer members s :=
  if Nat.eqb (length members) (length (labels s)) then
    Some (replay outer (combine members (labels s)) (stored_capacity s)
      (stored_seed s) (stored_separates s) (stored_seal s))
  else None.

Lemma combine_projections (rows : list (Target * nat)) :
  combine (map fst rows) (map snd rows) = rows.
Proof. induction rows as [|[t d] rows IH]; simpl; now try rewrite IH. Qed.

Theorem exact_replay_after_projection outer members r :
  outer = prefix r -> members = map fst (targets r) ->
  restore outer members (project r) = Some r.
Proof.
  intros -> ->. destruct r; unfold restore, project; simpl.
  rewrite !map_length, Nat.eqb_refl, combine_projections. reflexivity.
Qed.

Theorem projected_receipt_keeps_original_authority_check
    outer members r (accepted : Replay -> bool) :
  outer = prefix r -> members = map fst (targets r) ->
  option_map accepted (restore outer members (project r)) = Some (accepted r).
Proof. intros H H'. now rewrite (exact_replay_after_projection _ _ _ H H'). Qed.

Theorem wrong_domain_row_count_refuses outer members s :
  length members <> length (labels s) -> restore outer members s = None.
Proof. intros H. unfold restore. apply Nat.eqb_neq in H. now rewrite H. Qed.
End Projection.

Print Assumptions exact_replay_after_projection.
Print Assumptions projected_receipt_keeps_original_authority_check.
Print Assumptions wrong_domain_row_count_refuses.

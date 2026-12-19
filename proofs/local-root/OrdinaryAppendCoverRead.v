(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import OrdinaryNativeAppend.

(* Inputs are authenticated observations, not media claims or crypto proofs.
   Successor order, inode incarnation and generation are checked independently
   of the coverage identity. The selected rows are unchanged by either read. *)
Inductive View := ProjectPrefix | ReadInstalled.
Definition choose {Byte} byte_eq base root coverage root_coverage
  inode_birth current_birth version current_version (successor : bool)
  (expected actual : Tail Byte) : option View :=
  if root_coverage =? coverage then
    if successor && (inode_birth =? current_birth) && (version =? current_version)
       && covered byte_eq coverage root_coverage expected actual
    then Some ReadInstalled else None
  else if root =? base then Some ProjectPrefix else None.

Theorem installed_needs_exact_cover {Byte} byte_eq base root coverage root_coverage
  inode_birth current_birth version current_version successor
  (expected actual : Tail Byte) :
  choose byte_eq base root coverage root_coverage inode_birth current_birth
    version current_version successor expected actual = Some ReadInstalled ->
  successor = true /\ inode_birth = current_birth /\ version = current_version /\
  coverage = root_coverage /\ expected = actual.
Proof.
  unfold choose. destruct (root_coverage =? coverage) eqn:C.
  - destruct (successor && (inode_birth =? current_birth) &&
      (version =? current_version) && covered byte_eq coverage root_coverage expected actual) eqn:H;
      try discriminate. intros _. repeat rewrite andb_true_iff in H.
    destruct H as [[[Hs Hb] Hv] Exact]. apply Nat.eqb_eq in Hb, Hv, C.
    apply clear_needs_exact_cover in Exact. destruct Exact as [_ E]. now subst.
  - destruct (root =? base); discriminate.
Qed.

Theorem cover_mismatch_never_projects {Byte} byte_eq base root coverage
  inode_birth current_birth version current_version successor (expected actual : Tail Byte) :
  choose byte_eq base root coverage coverage inode_birth current_birth
    version current_version successor expected actual <> Some ProjectPrefix.
Proof. unfold choose. rewrite Nat.eqb_refl. destruct (_ && _); discriminate. Qed.

Theorem projected_needs_the_base {Byte} byte_eq base root coverage root_coverage
  inode_birth current_birth version current_version successor (expected actual : Tail Byte) :
  choose byte_eq base root coverage root_coverage inode_birth current_birth
    version current_version successor expected actual = Some ProjectPrefix -> root = base.
Proof.
  unfold choose. destruct (root_coverage =? coverage).
  - destruct (_ && _); discriminate.
  - destruct (root =? base) eqn:H; try discriminate. intros _. now apply Nat.eqb_eq.
Qed.

Print Assumptions installed_needs_exact_cover.
Print Assumptions cover_mismatch_never_projects.
Print Assumptions projected_needs_the_base.

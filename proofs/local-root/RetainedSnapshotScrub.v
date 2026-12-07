(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith.

(* The live owner serializes the request with deletion/publication. Scope and
   retention checks resolve the exact source's catalog and pinned root before
   the filesystem runs the authenticated transaction and payload verifier. *)
Inductive Report := Failed | Verified (transaction : nat).

Definition scrub (mounted_source exact_source : nat) (retained : option nat)
    (verify : nat -> bool) : Report :=
  if mounted_source =? exact_source then
    match retained with
    | Some root => if verify root then Verified root else Failed
    | None => Failed
    end
  else Failed.

Theorem pass_requires_the_exact_retained_root : forall mounted source retained verify root,
  scrub mounted source retained verify = Verified root ->
  mounted = source /\ retained = Some root /\ verify root = true.
Proof.
  intros mounted source [candidate|] verify root H; unfold scrub in H;
    destruct (mounted =? source) eqn:E; try discriminate.
  destruct (verify candidate) eqn:V; try discriminate.
  inversion H; subst. now apply Nat.eqb_eq in E.
Qed.

Theorem damaged_retained_root_never_falls_back_to_live : forall source old live verify,
  verify old = false -> verify live = true ->
  scrub source source (Some old) verify = Failed.
Proof. intros. unfold scrub. now rewrite Nat.eqb_refl, H. Qed.

Theorem scrub_cannot_change_published_state : forall (state : nat) mounted source retained verify,
  snd (scrub mounted source retained verify, state) = state.
Proof. reflexivity. Qed.

Print Assumptions pass_requires_the_exact_retained_root.
Print Assumptions damaged_retained_root_never_falls_back_to_live.
Print Assumptions scrub_cannot_change_published_state.

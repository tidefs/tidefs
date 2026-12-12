(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

(* Names stand for live identities, not inode numbers read from a peer.
   The trusted verifier and kernel are premises. This model does not prove
   isolation, Linux descriptor semantics, BLAKE3, or the implementation. *)
Record Job := job {
  request : nat;
  object : nat;
  bytes : nat;
  offset : nat;
  length : nat;
}.

Definition bound (a b : Job) :=
  (request a =? request b) && (object a =? object b) &&
  (bytes a =? bytes b) && (offset a =? offset b) && (length a =? length b).

Lemma bound_exact : forall a b, bound a b = true -> a = b.
Proof.
  intros [ar ao ab af al] [br bo bb bf bl]. cbn.
  unfold bound; cbn. repeat rewrite andb_true_iff.
  repeat rewrite Nat.eqb_eq. intros [[[[Hr Ho] Hb] Hf] Hl]. now subst.
Qed.

Definition verdict (owner : Job) (report : option (Job * nat)) expected
    trusted retired sealed framed current live :=
  match report with
  | Some (checked, digest) =>
      trusted && retired && sealed && framed && current && live &&
      bound owner checked && (digest =? expected)
  | None => false
  end.

Theorem admitted_reply_binds_exact_result : forall a b expected digest
    trusted retired sealed framed current live,
  verdict a (Some (b, digest)) expected trusted retired sealed framed current live = true ->
  a = b /\ digest = expected /\ trusted = true /\ retired = true /\
  sealed = true /\ framed = true /\ current = true /\ live = true.
Proof.
  intros. cbn in H. repeat rewrite andb_true_iff in H.
  destruct H as [[[[[[[Ht Hr] Hs] Hf] Hc] Hl] Hb] Hd].
  apply bound_exact in Hb. apply Nat.eqb_eq in Hd. intuition.
Qed.

Theorem no_reply_without_a_report : forall a expected t r s f c l,
  verdict a None expected t r s f c l = false.
Proof. reflexivity. Qed.

(* Separate transfer custody from verifier admission. A verifier never
   receives a member or an import fence. Running refers to a submitted job
   for which the verifier's terminal retirement has not been observed. *)
Definition transfer_pin_retired (terminal : bool) := terminal.
Definition release_verify_credit running terminal := negb running || terminal.

Theorem cancelling_a_reply_does_not_retire_custody :
  transfer_pin_retired false = false /\ release_verify_credit true false = false.
Proof. cbv; intuition. Qed.

Print Assumptions admitted_reply_binds_exact_result.
Print Assumptions no_reply_without_a_report.
Print Assumptions cancelling_a_reply_does_not_retire_custody.

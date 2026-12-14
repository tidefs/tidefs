(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Section SelectedEnvelope.
Context {Bytes Envelope Digest : Type}.
Variable identity : Bytes -> Digest.
Variable same_digest : Digest -> Digest -> bool.
Variable same_envelope : Envelope -> Envelope -> bool.
Variable admit : Envelope -> Bytes -> Prop.

Hypothesis digest_exact : forall a b, same_digest a b = true <-> a = b.
Hypothesis envelope_exact : forall a b, same_envelope a b = true <-> a = b.
(* Assumption about the selected receipt and digest, not a proof of BLAKE3. *)
Hypothesis selected_identity : forall selected read,
  identity read = identity selected -> read = selected.

Definition fresh (envelope : Envelope) (digest : Digest)
    (sample : option (Envelope * Bytes)) : option Bytes :=
  match sample with
  | Some (observed, body) =>
      if same_envelope observed envelope && same_digest (identity body) digest
      then Some body else None
  | None => None
  end.

Lemma exact_selected_fill checked selected sample bytes :
  fresh checked (identity selected) sample = Some bytes ->
  sample = Some (checked, selected) /\ bytes = selected.
Proof.
  destruct sample as [[observed body]|]; simpl; [|discriminate].
  destruct (same_envelope observed checked && same_digest (identity body) (identity selected)) eqn:H;
    [|discriminate]. intros E. inversion E; subst bytes.
  apply andb_true_iff in H as [F G]. apply envelope_exact in F.
  apply digest_exact in G. apply selected_identity in G. now subst observed body.
Qed.

Lemma admitted_checks_hold checked selected sample bytes :
  admit checked selected -> fresh checked (identity selected) sample = Some bytes ->
  admit checked bytes.
Proof. intros A F. apply exact_selected_fill in F as [_ ->]. exact A. Qed.

Lemma rejects_changed_envelope checked selected observed read :
  observed <> checked -> fresh checked (identity selected) (Some (observed, read)) = None.
Proof.
  intros H. simpl. destruct (same_envelope observed checked) eqn:E; [|reflexivity].
  apply envelope_exact in E. contradiction.
Qed.

Lemma rejects_changed_body checked selected observed read :
  read <> selected -> fresh checked (identity selected) (Some (observed, read)) = None.
Proof.
  intros H. simpl. destruct (same_envelope observed checked); [|reflexivity]. simpl.
  destruct (same_digest (identity read) (identity selected)) eqn:E; [|reflexivity].
  apply digest_exact in E. apply selected_identity in E. contradiction.
Qed.

Lemma rejects_incomplete_read checked selected :
  fresh checked (identity selected) None = None.
Proof. reflexivity. Qed.
End SelectedEnvelope.

Print Assumptions exact_selected_fill.
Print Assumptions admitted_checks_hold.
Print Assumptions rejects_changed_envelope.
Print Assumptions rejects_changed_body.
Print Assumptions rejects_incomplete_read.

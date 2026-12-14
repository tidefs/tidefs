(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.
Import ListNotations.

(* Each request runs under the filesystem owner. Its source list is supplied
   by the authenticated Pool selector and the data-retaining snapshot table,
   not a scan of unrelated slots. Verification of root objects before stream
   export is a separate step, represented by [verified]. *)
Definition identity := (nat * nat * nat)%type.
Definition identity_eq (a b : identity) : bool :=
  let '(tx, gen, sum) := a in let '(tx', gen', sum') := b in
  (tx =? tx') && (gen =? gen') && (sum =? sum').

Lemma identity_eq_exact a b : identity_eq a b = true <-> a = b.
Proof.
  destruct a as [[tx gen] sum], b as [[tx' gen'] sum']; simpl.
  rewrite !andb_true_iff, !Nat.eqb_eq. split.
  - intros [[-> ->] ->]; reflexivity.
  - intros H; inversion H; auto.
Qed.

Section Admission.
  Context {root : Type}.
  Variable identify : root -> identity.
  Variable verified : root -> bool.
  Definition candidates selected retained key :=
    filter (fun r => identity_eq (identify r) key) (selected :: retained).
  Definition resolve selected retained key :=
    match candidates selected retained key with
    | [r] => Some r
    | _ => None
    end.
  Definition send_base selected retained key :=
    match resolve selected retained key with
    | Some r => if verified r then Some r else None
    | None => None
    end.

  Theorem stream_requires_exact_authorized_base selected retained key r :
    send_base selected retained key = Some r ->
    (r = selected \/ In r retained) /\ identify r = key /\ verified r = true.
  Proof.
    unfold send_base, resolve. destruct (candidates selected retained key)
      as [|candidate [|other rest]] eqn:H; try discriminate.
    destruct (verified candidate) eqn:V; try discriminate.
    intros E. inversion E; subst candidate.
    assert (Hin : In r (candidates selected retained key)) by (rewrite H; now left).
    unfold candidates in Hin. apply filter_In in Hin as [Hin Heq].
    apply identity_eq_exact in Heq. simpl in Hin. intuition congruence.
  Qed.

  Theorem missing_or_ambiguous_never_exports selected retained key :
    candidates selected retained key = [] \/
    (exists a b rest, candidates selected retained key = a :: b :: rest) ->
    send_base selected retained key = None.
  Proof. unfold send_base, resolve. intros [->|(a & b & rest & ->)]; reflexivity. Qed.

  Theorem failed_verification_never_substitutes_a_root selected retained key r :
    candidates selected retained key = [r] -> verified r = false ->
    send_base selected retained key = None.
  Proof. unfold send_base, resolve. intros -> ->; reflexivity. Qed.
End Admission.

Print Assumptions stream_requires_exact_authorized_base.
Print Assumptions missing_or_ambiguous_never_exports.
Print Assumptions failed_verification_never_substitutes_a_root.

(* CLI syntax admission precedes source discovery; the codec supplies
   a key only after checking its exact length and hexadecimal digits. *)
Definition admit_send_mode (incremental : bool) (decoded : option identity)
    : option (option identity) :=
  match incremental, decoded with
  | true, Some key => Some (Some key)
  | false, None => Some None
  | _, _ => None
  end.

Definition discover_send_source {result : Type} (incremental : bool)
    (decoded : option identity) (discover : option identity -> result) :=
  option_map discover (admit_send_mode incremental decoded).

Theorem missing_or_invalid_key_never_discovers_source {result : Type}
    (discover : option identity -> result) :
  discover_send_source true None discover = None.
Proof. reflexivity. Qed.

Theorem syntax_admission_preserves_exact_key key :
  admit_send_mode true (Some key) = Some (Some key).
Proof. reflexivity. Qed.

Theorem supplied_key_never_discovers_full_source {result : Type} key
    (discover : option identity -> result) :
  discover_send_source false (Some key) discover = None.
Proof. reflexivity. Qed.

(* Before deciding whether an incremental record belongs in the wire stream,
   the visitor reads and verifies it. A damaged record that matches the base
   index still aborts the private stage, rather than disappearing from it. *)
Definition stage_record {record : Type} (verified content matches_base : bool)
    (r : record) : option (list record) :=
  if verified then Some (if content && matches_base then [] else [r]) else None.

Theorem omission_requires_verified_base_content {record : Type}
    verified content matches_base (r : record) :
  stage_record verified content matches_base r = Some [] ->
  verified = true /\ content = true /\ matches_base = true.
Proof. destruct verified, content, matches_base; cbn; intuition discriminate. Qed.

Theorem corrupt_unchanged_content_aborts_the_stage {record : Type} (r : record) :
  stage_record false true true r = None.
Proof. reflexivity. Qed.

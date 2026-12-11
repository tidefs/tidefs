(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List.
Import ListNotations.

(* The adapter enumerates commits that become reachable at the destination
   and reads original Git metadata. Approved compares exact identities. *)
Section Policy.
Context {Identity : Type} (approved : Identity -> bool).
Definition commit := (Identity * Identity)%type.
Definition check (row : commit) : bool :=
  approved (fst row) && approved (snd row).
Definition permit (configured complete : bool) (outgoing : list commit) :=
  configured && complete && forallb check outgoing.

Theorem push_permitted_only_if_every_author_and_committer_is_approved :
  forall configured complete outgoing a c,
    permit configured complete outgoing = true -> In (a,c) outgoing ->
    approved a = true /\ approved c = true.
Proof.
  intros configured complete outgoing a c H Hin.
  unfold permit in H. apply andb_true_iff in H as [_ H].
  rewrite forallb_forall in H. specialize (H (a,c) Hin).
  unfold check in H. now apply andb_true_iff in H.
Qed.

Theorem no_push_without_configuration_or_complete_enumeration :
  forall configured complete outgoing,
    permit configured complete outgoing = true ->
    configured = true /\ complete = true.
Proof.
  intros configured complete outgoing H. unfold permit in H.
  apply andb_true_iff in H as [H _]. now apply andb_true_iff in H.
Qed.
End Policy.

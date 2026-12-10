(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import List Arith Lia.
Import ListNotations.

(* Authenticated rows and delta enter the model by logical chunk ordinal.
   Grafting the old manifest below a newly keyed left spine preserves
   row identity, including holes. Header encoding and publication are
   outside this model; they still use the full retained-graph verifier. *)
Section Growth.
Context {Ref : Type}.
Variables (old : nat -> option Ref) (delta : nat -> option (option Ref)).
Variable old_span : nat.
Hypothesis old_outside : forall q, old_span <= q -> old q = None.
Definition original q := if q <? old_span then old q else None.
Definition grown q := match delta q with Some edit => edit | None => original q end.

Lemma retained_ordinal q : delta q = None -> grown q = old q.
Proof.
  unfold grown, original. intros ->. destruct (q <? old_span) eqn:B; auto.
  symmetry. apply old_outside. now apply Nat.ltb_ge.
Qed.
Lemma edit_wins_in_both_subtrees q edit : delta q = Some edit -> grown q = edit.
Proof. unfold grown. now intros ->. Qed.
End Growth.

(* Page reservation is the union of dirty paths and newly needed clean
   left-spine pages. An untouched page can be newly staged only on that
   spine, including the old manifest re-encoded as an index child. *)
Section Reservation.
Context {Page : Type}.
Variable equal : forall a b : Page, {a = b} + {a <> b}.
Variables (dirty_paths spine : list Page) (staged : list Page).
Definition charge := nodup equal (dirty_paths ++ spine).

Lemma reserved_new_path p : In p dirty_paths \/ In p spine -> In p charge.
Proof. unfold charge. rewrite nodup_In, in_app_iff. auto. Qed.
Lemma staged_pages_fit : NoDup staged ->
  (forall p, In p staged -> In p dirty_paths \/ In p spine) ->
  length staged <= length charge.
Proof.
  intros U R. apply NoDup_incl_length; [exact U|].
  unfold incl. intros p I. now apply reserved_new_path, R.
Qed.
End Reservation.

Lemma frame_credit_is_sufficient dirty charge data pages slots :
  data <= dirty -> pages <= charge ->
  3 + dirty + charge <= slots -> 3 + data + pages <= slots.
Proof. lia. Qed.

Print Assumptions retained_ordinal.
Print Assumptions edit_wins_in_both_subtrees.
Print Assumptions staged_pages_fit.
Print Assumptions frame_credit_is_sufficient.

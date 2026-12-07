(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool PeanoNat Strings.String.
Import ListNotations.

(* A live exclusive owner has verified the retained graph through its known
   tip. Detached descriptions are an additional, disjoint source of roots. *)
Inductive source := Retained | Detached.
Definition protections := [Retained; Detached].
Definition eligible (marked : source -> nat -> bool) s :=
  forallb (fun p => negb (marked p s)) protections.
Definition batch marked start count budget :=
  firstn budget (filter (eligible marked) (seq start count)).
Lemma included_prefix {A} n (xs:list A) x : In x (firstn n xs) -> In x xs.
Proof. intros H. rewrite <- (firstn_skipn n xs); apply in_or_app; auto. Qed.
Theorem granted_slot marked start count budget s : In s (batch marked start count budget) ->
  start <= s < start+count /\ forall p, marked p s = false.
Proof.
  unfold batch; intro H; apply included_prefix, filter_In in H as [I E].
  split; [now apply in_seq|]. unfold eligible in E; rewrite forallb_forall in E.
  intro p; apply negb_true_iff; apply E; destruct p; simpl; auto.
Qed.
Theorem any_batch_overwrite_preserves_a_pin {A} marked start count budget
    (before replacements:nat -> A) p s : marked p s = true ->
  (if in_dec Nat.eq_dec s (batch marked start count budget) then replacements s else before s) = before s.
Proof. intro M. destruct (in_dec _ _ _) as [Hin|]; auto.
  apply granted_slot in Hin as [_ P]. specialize (P p); congruence. Qed.

(* Produce the membership expression from the same list, not a second list
   in the storage driver. The trusted seam is the BTreeMap/Set membership and
   the extraction of protected addresses under the live owner lock. *)
Local Open Scope string_scope.
Definition absent p := match p with Retained => "!retained.places.contains_key(s)"
                                         | Detached => "!pinned.contains(s)" end.
Definition rust_guard := concat " && " (map absent protections).
Set Printing Width 1000000.
Redirect "slot_guard" Eval vm_compute in rust_guard.

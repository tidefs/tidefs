(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One admitted attempt. Identities stand for exact, unforgeable runtime
   references. The provider reports a terminal result; it is not the
   authority for the installed root, the selector, or the final seal. *)
Record binding := { owner : nat; request : nat; backing : nat }.
Definition matches a b :=
  (owner a =? owner b) && (request a =? request b) && (backing a =? backing b).

Inductive phase := Posted | Prepared | Selected | Installed | Fenced.

(* Posted retains provider custody. Prepared and Selected retain the
   publication exclusion but no longer need the provider slot. *)
Definition slot_held p := match p with Posted => true | _ => false end.
Definition wake_allowed p := match p with Installed | Fenced => true | _ => false end.

Definition collect p expected observed terminal verified current :=
  match p with
  | Posted =>
      if matches expected observed && terminal then
        if verified && current then Prepared else Fenced
      else Posted
  | _ => p
  end.

Definition select p verified :=
  match p with Prepared => if verified : bool then Selected else Fenced | _ => p end.

Definition seal p barrier current :=
  match p with Selected => if barrier && current then Installed else Fenced | _ => p end.

Definition visible_live (old next : nat) p := match p with Installed => next | _ => old end.
Definition acknowledged p := match p with Installed => true | _ => false end.

Lemma exact_match a b : matches a b = true -> a = b.
Proof.
  destruct a as [o i v], b as [o' i' v']; unfold matches; simpl.
  intros E. apply andb_true_iff in E as [E V].
  apply andb_true_iff in E as [O I].
  apply Nat.eqb_eq in O, I, V. now subst.
Qed.

Theorem foreign_backing_or_request_cannot_release expected observed terminal verified current :
  expected <> observed ->
  collect Posted expected observed terminal verified current = Posted.
Proof.
  intros H. simpl. destruct (matches expected observed) eqn:E; [|reflexivity].
  now apply exact_match in E.
Qed.

Theorem nonterminal_result_keeps_custody expected observed verified current :
  slot_held (collect Posted expected observed false verified current) = true.
Proof. simpl. now rewrite andb_false_r. Qed.

Theorem prepared_result_releases_only_provider_custody p expected observed terminal verified current :
  p = Posted -> collect p expected observed terminal verified current = Prepared ->
  expected = observed /\ terminal = true /\ verified = true /\ current = true /\
  slot_held Prepared = false /\ wake_allowed Prepared = false /\ acknowledged Prepared = false.
Proof.
  intros -> H. simpl in H.
  destruct (matches expected observed && terminal) eqn:E; [|discriminate].
  destruct (verified && current) eqn:V; [|discriminate].
  apply andb_true_iff in E as [Same Term], V as [Ok Current].
  apply exact_match in Same. now repeat split.
Qed.

Theorem selector_is_not_a_live_ack old next :
  visible_live old next (select Prepared true) = old /\
  acknowledged (select Prepared true) = false /\ wake_allowed (select Prepared true) = false.
Proof. now repeat split. Qed.

Theorem stale_or_failed_original_result_fences expected observed verified current :
  expected = observed -> verified && current = false ->
  collect Posted expected observed true verified current = Fenced.
Proof.
  intros <- Failed. unfold collect, matches. destruct expected; simpl.
  now rewrite !Nat.eqb_refl, Failed.
Qed.

Theorem final_seal_failure_does_not_install old next current :
  seal Selected false current = Fenced /\
  visible_live old next (seal Selected false current) = old /\
  acknowledged (seal Selected false current) = false /\
  wake_allowed (seal Selected false current) = true.
Proof. now repeat split. Qed.

Theorem only_current_sealed_selection_can_newly_install p barrier current :
  p <> Installed -> acknowledged (seal p barrier current) = true ->
  p = Selected /\ barrier = true /\ current = true.
Proof.
  destruct p; simpl; try congruence.
  destruct barrier, current; intuition discriminate.
Qed.

Print Assumptions foreign_backing_or_request_cannot_release.
Print Assumptions nonterminal_result_keeps_custody.
Print Assumptions prepared_result_releases_only_provider_custody.
Print Assumptions selector_is_not_a_live_ack.
Print Assumptions stale_or_failed_original_result_fences.
Print Assumptions final_seal_failure_does_not_install.
Print Assumptions only_current_sealed_selection_can_newly_install.

(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One existing Pool-selected assignment. Addresses stand for physical
   bytes, and Expected includes the exact framing and assigned births. *)
Record Assignment := {
  start : nat;
  width : nat;
  Expected : nat -> nat
}.

Definition inside a i := (start a <=? i) && (i <? start a + width a).

(* A staging planner can choose bytes after the old stop header even
   while they lie inside the full ordinary append window. *)
Definition disjoint_append_window a low high :=
  (start a + width a <=? low) || (high <=? start a).

Theorem disjoint_append_window_cannot_spend_workspace a low high i :
  disjoint_append_window a low high = true -> low <= i < high -> inside a i = false.
Proof.
  unfold disjoint_append_window, inside. intros Separate I.
  apply orb_true_iff in Separate as [Before | After].
  - apply Nat.leb_le in Before.
    assert ((i <? start a + width a) = false) as Outside by (apply Nat.ltb_ge; lia).
    now rewrite Outside, andb_false_r.
  - apply Nat.leb_le in After.
    assert ((start a <=? i) = false) as Outside by (apply Nat.leb_gt; lia).
    now rewrite Outside.
Qed.

Example after_stop_can_still_be_in_the_append_window :
  let a := {| start := 8; width := 2; Expected := fun _ => 0 |} in
  7 <= start a /\ disjoint_append_window a 4 16 = false /\ inside a 8 = true.
Proof. cbn. split; [lia | now split]. Qed.

Print Assumptions disjoint_append_window_cannot_spend_workspace.

Definition Media := nat -> nat.
Definition write a (previous observed : Media) : Media :=
  fun i => if inside a i then observed i else previous i.

Inductive Choice := Predecessor | Unsettled | Completion.

(* These are authenticated observations tied to this assignment, not
   comparisons of sequence numbers. A split is never a coherent choice. *)
Inductive Observation := Old | New | Unknown.
Definition resolve_pair root inventory :=
  match root, inventory with
  | Old, Old => Predecessor
  | New, New => Completion
  | _, _ => Unsettled
  end.

Theorem split_observations_do_not_choose_a_root :
  resolve_pair Old New = Unsettled /\ resolve_pair New Old = Unsettled.
Proof. split; reflexivity. Qed.

Record State := {
  choice : Choice;
  bytes : Media;
  append_cursor : nat;
  receipt_ceiling : nat
}.

(* The observations are supplied by the existing Pool owner, not inferred
   from the bytes in the workspace. Exclusion covers every recoverable
   predecessor, including repair/fallback, and ordinary allocator views. *)
Record Authority := {
  exact_assignment : bool;
  custody_ended : bool;
  excluded : bool
}.

Definition may_rewrite auth s :=
  match choice s with
  | Predecessor => exact_assignment auth && custody_ended auth && excluded auth
  | _ => false
  end.

(* A crash during a retry may leave arbitrary contents in the assigned
   range. No write outside that range or advance of another allocator is
   admitted by this transition. *)
Definition retry a auth s observed :=
  if may_rewrite auth s then
    {| choice := choice s; bytes := write a (bytes s) observed;
       append_cursor := append_cursor s; receipt_ceiling := receipt_ceiling s |}
  else s.

Fixpoint retries a s (attempts : list (Authority * Media)) :=
  match attempts with
  | [] => s
  | (auth, image) :: rest => retries a (retry a auth s image) rest
  end.

Theorem any_number_of_tears_preserves_ordinary_state a s attempts :
  let final := retries a s attempts in
  choice final = choice s /\
  append_cursor final = append_cursor s /\
  receipt_ceiling final = receipt_ceiling s /\
  forall i, inside a i = false -> bytes final i = bytes s i.
Proof.
  revert s. induction attempts as [|[auth image] rest IH]; intro s; cbn [retries].
  - repeat split; reflexivity.
  - specialize (IH (retry a auth s image)). unfold retry in *.
    destruct (may_rewrite auth s); [|exact IH].
    destruct IH as (ChoiceSame & CursorSame & CeilingSame & Outside).
    repeat split; try assumption. intros i H.
    rewrite (Outside i H). cbn [bytes]. unfold write. now rewrite H.
Qed.

Theorem disputed_authority_and_completed_choices_cannot_rewrite a auth s observed :
  choice s <> Predecessor \/ exact_assignment auth = false \/
  custody_ended auth = false \/ excluded auth = false -> retry a auth s observed = s.
Proof.
  intros H. unfold retry, may_rewrite. destruct (choice s); try reflexivity.
  destruct H as [H | [H | [H | H]]]; try congruence;
    rewrite H; repeat rewrite andb_false_r; reflexivity.
Qed.

Definition matches a media :=
  forallb (fun i => media i =? Expected a i) (seq (start a) (width a)).

(* [sealed] requires a successful member barrier under this exact attempt
   before fresh readback; it is not inferred from a plausible header. *)
Definition may_select a auth s (sealed : bool) :=
  may_rewrite auth s && sealed && (0 <? width a) && matches a (bytes s).

Theorem selection_requires_exact_sealed_workspace a auth s sealed :
  may_select a auth s sealed = true ->
  may_rewrite auth s = true /\ sealed = true /\ 0 < width a /\
  forall i, inside a i = true -> bytes s i = Expected a i.
Proof.
  unfold may_select, matches. rewrite !andb_true_iff.
  intros (((Rewrite & Sealed) & Nonempty) & Match).
  apply Nat.ltb_lt in Nonempty. repeat split; try assumption.
  intros i InRange. unfold inside in InRange.
  apply andb_true_iff in InRange as [Low High].
  apply Nat.leb_le in Low. apply Nat.ltb_lt in High.
  apply forallb_forall with (x := i) in Match.
  - now apply Nat.eqb_eq in Match.
  - apply in_seq. lia.
Qed.

Theorem after_any_tears_one_exact_rewrite_can_be_verified a auth s attempts :
  0 < width a -> may_rewrite auth s = true ->
  may_select a auth (retry a auth (retries a s attempts) (Expected a)) true = true.
Proof.
  intros Nonempty Allowed.
  destruct (any_number_of_tears_preserves_ordinary_state a s attempts) as [ChoiceSame _].
  assert (May : may_rewrite auth (retries a s attempts) = true).
  { unfold may_rewrite in *. now rewrite ChoiceSame. }
  assert (MayFinal : may_rewrite auth (retry a auth (retries a s attempts) (Expected a)) = true).
  { unfold retry. rewrite May. exact May. }
  apply Nat.ltb_lt in Nonempty. unfold may_select. rewrite MayFinal, Nonempty.
  cbn. unfold retry. rewrite May. cbn [bytes].
  unfold matches. apply forallb_forall. intros i I.
  apply in_seq in I as [Low High]. unfold write, inside.
  apply Nat.leb_le in Low. apply Nat.ltb_lt in High.
  now rewrite Low, High, Nat.eqb_refl.
Qed.

Print Assumptions any_number_of_tears_preserves_ordinary_state.
Print Assumptions split_observations_do_not_choose_a_root.
Print Assumptions disputed_authority_and_completed_choices_cannot_rewrite.
Print Assumptions selection_requires_exact_sealed_workspace.
Print Assumptions after_any_tears_one_exact_rewrite_can_be_verified.

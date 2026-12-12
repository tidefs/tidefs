(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.PeanoNat.
Import ListNotations.

Section Retirement.
Context {Key Root : Type}.
Variable reaches : Root -> Key -> bool.

Definition held (pins : list Root) (key : Key) : bool :=
  existsb (fun root => reaches root key) pins.

Inductive decision := Retain | Park | Delete.

(* Durable catalog reachability takes precedence, as releasing that root can
   nominate the key again. A transient pin is different: park without consuming
   the key. A restart loses process-local handles but not the durable cursor. *)
Definition step (catalog : Key -> bool) (pins : list Root) (key : Key) :=
  if catalog key then Retain else if held pins key then Park else Delete.

Definition tail_after_step catalog pins (plan : list Key) : list Key :=
  match plan with
  | [] => []
  | key :: rest => match step catalog pins key with
                   | Park => plan
                   | _ => rest
                   end
  end.

Theorem deleting_excludes_every_root catalog pins key :
  step catalog pins key = Delete ->
  catalog key = false /\ forall root, In root pins -> reaches root key = false.
Proof.
  unfold step. destruct (catalog key); try discriminate.
  destruct (held pins key) eqn:H; try discriminate.
  intros _. split; [reflexivity|]. intros root Pin.
  destruct (reaches root key) eqn:R; [|reflexivity].
  assert (held pins key = true).
  { apply existsb_exists. now exists root. }
  congruence.
Qed.

Theorem parked_key_remains_owned catalog pins key rest root :
  catalog key = false -> In root pins -> reaches root key = true ->
  tail_after_step catalog pins (key :: rest) = key :: rest.
Proof.
  intros C Pin R. simpl. unfold step. rewrite C.
  assert (held pins key = true).
  { apply existsb_exists. now exists root. }
  now rewrite H.
Qed.

Theorem last_pin_closed_allows_retry catalog key :
  catalog key = false -> step catalog [] key = Delete.
Proof. intro C. unfold step. now rewrite C. Qed.

(* An idle turn is not permission to spend an outstanding foreground claim.
   A partial protection scan or lost authority authorizes no deletion. *)
Definition idle_step (ready funded complete : bool) catalog pins key :=
  if ready && funded && complete then step catalog pins key else Park.

Theorem idle_delete_needs_clean_exact_authority ready funded complete catalog pins key :
  idle_step ready funded complete catalog pins key = Delete ->
  ready = true /\ funded = true /\ complete = true /\
  catalog key = false /\ forall root, In root pins -> reaches root key = false.
Proof.
  unfold idle_step. destruct ready, funded, complete; simpl; try discriminate.
  intros D. repeat split; try reflexivity;
    now apply deleting_excludes_every_root in D.
Qed.

Theorem idle_after_claim_settles catalog key :
  catalog key = false ->
  idle_step true false true catalog [] key = Park /\
  idle_step true true true catalog [] key = Delete.
Proof. intro C. split; [reflexivity | now apply last_pin_closed_allows_retry]. Qed.

(* The handle's own pin switches only if publication returned success. The
   caller holds exclusive authority during publication and pin advancement. *)
Definition pin_after_flush (committed : bool) (old new : Root) : Root :=
  if committed then new else old.

Theorem failed_flush_keeps_pin old new : pin_after_flush false old new = old.
Proof. reflexivity. Qed.

Theorem successful_flush_advances_pin old new : pin_after_flush true old new = new.
Proof. reflexivity. Qed.
End Retirement.

Section IdlePlanSelection.
Context {Cursor : Type}.
Variable eligible : Cursor -> bool.

(* The selected root bounds this list. Consult only cursor metadata until
   choosing the first completed cursor or one whose body fits the idle budget.
   None is a no-op; a skipped cursor still owns all of its outstanding keys. *)
Fixpoint select (cursors : list Cursor) : option (list Cursor * Cursor * list Cursor) :=
  match cursors with
  | [] => None
  | cursor :: rest =>
      if eligible cursor then Some ([], cursor, rest)
      else match select rest with
           | Some (before, chosen, after) => Some (cursor :: before, chosen, after)
           | None => None
           end
  end.

Theorem select_reaches_first_eligible before chosen after :
  Forall (fun cursor => eligible cursor = false) before ->
  eligible chosen = true ->
  select (before ++ chosen :: after) = Some (before, chosen, after).
Proof.
  intros Skipped Ready. induction Skipped; simpl; [now rewrite Ready|].
  now rewrite H, IHSkipped.
Qed.

Theorem selected_plan_is_eligible cursors before chosen after :
  select cursors = Some (before, chosen, after) ->
  cursors = before ++ chosen :: after /\ eligible chosen = true.
Proof.
  revert before chosen after. induction cursors as [|c cursors IH];
    intros before chosen after Selection; simpl in Selection; [discriminate|].
  destruct (eligible c) eqn:E.
  - inversion Selection; subst. now split.
  - destruct (select cursors) as [[[prefix cursor] suffix]|] eqn:Found;
      try discriminate.
    inversion Selection; subst. specialize (IH _ _ _ eq_refl) as [Split Ready].
    simpl. now rewrite <- Split.
Qed.

(* With successful publication, replace only the chosen cursor by its bounded
   successor, or remove it when completed. This does not retire any key from
   an ineligible plan on its own authority. Key checks still use idle_step. *)
Definition update (cursors : list Cursor) (replacement : list Cursor) : list Cursor :=
  match select cursors with
  | Some (before, _, after) => before ++ replacement ++ after
  | None => cursors
  end.

Theorem idle_update_preserves_deferred_plans before chosen after replacement :
  Forall (fun cursor => eligible cursor = false) before ->
  eligible chosen = true ->
  update (before ++ chosen :: after) replacement = before ++ replacement ++ after.
Proof.
  intros Skipped Ready. unfold update.
  now rewrite select_reaches_first_eligible.
Qed.
End IdlePlanSelection.

Section IdlePlanBudget.
Context {Cursor : Type}.
Variable cost : Cursor -> nat.
Variable can_advance : Cursor -> bool.

(* Charge a whole authenticated plan read, even when its first key parks.
   Skipping an ineligible plan costs nothing and changes no cursor. A
   completed plan can advance cleanup without a body read (cost zero). *)
Fixpoint first_progress (budget : nat) (cursors : list Cursor)
    : option Cursor * nat :=
  match cursors with
  | [] => (None, budget)
  | cursor :: rest =>
      if Nat.leb (cost cursor) budget then
        let left := budget - cost cursor in
        if can_advance cursor then (Some cursor, left)
        else first_progress left rest
      else first_progress budget rest
  end.

Theorem first_progress_never_exceeds_budget cursors budget chosen left :
  first_progress budget cursors = (chosen, left) -> left <= budget.
Proof.
  revert budget chosen left. induction cursors as [|c cursors IH];
    intros budget chosen left Result; simpl in Result.
  - now inversion Result.
  - destruct (Nat.leb (cost c) budget).
    + assert (Bound : budget - cost c <= budget) by apply Nat.le_sub_l.
      destruct (can_advance c).
      * now inversion Result; subst.
      * apply (Nat.le_trans _ _ _ (IH _ _ _ Result) Bound).
    + now apply IH in Result.
Qed.

Theorem parked_plan_allows_next_if_funded budget parked next rest :
  Nat.leb (cost parked) budget = true -> can_advance parked = false ->
  Nat.leb (cost next) (budget - cost parked) = true -> can_advance next = true ->
  first_progress budget (parked :: next :: rest) =
  (Some next, budget - cost parked - cost next).
Proof. simpl. intros A B C D. now rewrite A, B, C, D. Qed.
End IdlePlanBudget.

(* The owner projects one selected root, without consulting the candidate
   bodies, the last attempt, or the physical allocator. A completed plan (its
   count equals its next index) remains visible until cursor removal selects. *)
Definition release_debt (cursors : list (nat * nat)) : nat * nat :=
  (length cursors, fold_right (fun '(count, next) rest => count - next + rest) 0 cursors).

Theorem unselected_release_does_not_change_debt selected staged published :
  published = false ->
  release_debt (if published then staged else selected) = release_debt selected.
Proof. now intros ->. Qed.

Theorem completed_release_is_visible_until_removed count :
  release_debt [(count, count)] = (1, 0) /\ release_debt [] = (0, 0).
Proof. unfold release_debt. simpl. rewrite Nat.sub_diag. auto. Qed.

Section BoundedReleasePublication.
Context {Key : Type}.

(* Each split takes exactly one bounded prefix. Instantiating fuel with the
   input length suffices; the Rust slice iterator terminates at the same end. *)
Fixpoint release_chunks (fuel width : nat) (keys : list Key) : list (list Key) :=
  match fuel, keys with
  | S remaining, _ :: _ =>
      firstn (S width) keys :: release_chunks remaining width (skipn (S width) keys)
  | _, _ => []
  end.

Theorem release_chunks_preserve_candidates fuel width keys :
  length keys <= fuel -> concat (release_chunks fuel width keys) = keys.
Proof.
  revert keys. induction fuel as [|fuel IH]; intros [|k ks] Enough; simpl in *; try reflexivity.
  - now inversion Enough.
  - rewrite IH.
    + exact (firstn_skipn (S width) (k :: ks)).
    + rewrite length_skipn. apply Nat.le_trans with (m := length ks).
      * apply Nat.le_sub_l.
      * now apply Nat.succ_le_mono in Enough.
Qed.

Theorem release_chunks_fit_scan fuel width keys :
  Forall (fun plan => length plan <= S width) (release_chunks fuel width keys).
Proof.
  revert keys. induction fuel as [|fuel IH]; intros [|k ks].
  - constructor.
  - constructor.
  - constructor.
  - change (Forall (fun plan => length plan <= S width)
      (firstn (S width) (k :: ks) :: release_chunks fuel width (skipn (S width) (k :: ks)))).
    constructor.
    + rewrite length_firstn. apply Nat.le_min_l.
    + apply IH.
Qed.

(* A prepared subset of dependencies cannot authorize a subset of cursor rows. *)
Definition release_selection (published : bool) (old plans : list (list Key)) :=
  if published then old ++ plans else old.

Theorem split_release_selects_all_or_none old plans published :
  release_selection published old plans = old \/
  release_selection published old plans = old ++ plans.
Proof. now destruct published; [right | left]. Qed.
End BoundedReleasePublication.
Print Assumptions release_chunks_preserve_candidates.
Print Assumptions release_chunks_fit_scan.
Print Assumptions split_release_selects_all_or_none.

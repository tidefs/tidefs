(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Lia.
Import ListNotations.

(* Logical view of a fixed-height immutable map. A leaf delta is either a
   new reference or a deletion. A missing delta preserves the old binding. *)
Section Overlay.
Context {Slot Ref : Type}.
Variable equal_slot : Slot -> Slot -> bool.
Hypothesis equal_slot_spec : forall a b, equal_slot a b = true <-> a = b.
Variable old : Slot -> option Ref.
Definition Delta := (Slot * option Ref)%type.
Definition apply (view : Slot -> option Ref) (delta : Delta) slot :=
  if equal_slot slot (fst delta) then snd delta else view slot.
Fixpoint batch (changes : list Delta) slot :=
  match changes with
  | [] => old slot
  | delta :: rest =>
      if equal_slot slot (fst delta) then snd delta else batch rest slot
  end.

Theorem one_batch_matches_sequential changes slot :
  batch changes slot = fold_right (fun d view => apply view d) old changes slot.
Proof.
  induction changes as [|d rest IH]; simpl; auto.
  unfold apply. now destruct (equal_slot slot (fst d)).
Qed.

Theorem disjoint_slot_retains_reference changes slot :
  Forall (fun d => fst d <> slot) changes -> batch changes slot = old slot.
Proof.
  intro H. induction H as [|d rest Nd All IH]; simpl; auto.
  destruct (equal_slot slot (fst d)) eqn:E; auto.
  apply equal_slot_spec in E. symmetry in E. contradiction.
Qed.
End Overlay.

Section CapturedFlatMap.
Context {Slot Ref : Type}.
Variable equal_slot : Slot -> Slot -> bool.
Hypothesis equal_slot_spec : forall a b, equal_slot a b = true <-> a = b.

Definition captured_flat_delta authenticated current
    (captured : Slot -> option Ref) (edits : list (Slot * option Ref)) slot :=
  if authenticated && current then Some (batch equal_slot captured edits slot) else None.

Theorem captured_flat_delta_matches_live authenticated current captured live edits slot :
  authenticated = true -> current = true -> captured = live ->
  captured_flat_delta authenticated current captured edits slot =
  Some (fold_right (fun d view => apply equal_slot view d) live edits slot).
Proof. intros -> -> ->. unfold captured_flat_delta. simpl. now rewrite one_batch_matches_sequential. Qed.

Theorem captured_flat_delta_refuses_bad_source authenticated current captured edits slot :
  authenticated = false \/ current = false ->
  captured_flat_delta authenticated current captured edits slot = None.
Proof. intros [-> | ->]; [reflexivity | now destruct authenticated]. Qed.

Theorem captured_flat_delta_retains_untouched_slot captured edits slot :
  Forall (fun d => fst d <> slot) edits ->
  captured_flat_delta true true captured edits slot = Some (captured slot).
Proof. intro H. unfold captured_flat_delta. simpl. now rewrite disjoint_slot_retains_reference. Qed.
End CapturedFlatMap.

(* An empty level-zero map starts with no children. Its packed leaves are
   the complete successor bindings; a tombstone leaves the slot empty. *)
Section EmptyFlatMap.
Context {Slot Ref : Type}.
Variable equal_slot : Slot -> Slot -> bool.
Definition empty : Slot -> option Ref := fun _ => None.

Fixpoint flat_children (changes : list (Slot * option Ref)) slot :=
  match changes with
  | [] => None
  | (key, value) :: rest =>
      if equal_slot slot key then value else flat_children rest slot
  end.

Theorem detached_empty_flat_matches_guarded changes slot :
  flat_children changes slot = batch equal_slot empty changes slot.
Proof.
  induction changes as [|[key value] rest IH]; simpl; auto.
  now destruct (equal_slot slot key).
Qed.
End EmptyFlatMap.

(* With two radix levels, route each edit to its parent and apply the
   flat fold to the authenticated child, or to an empty child slot. *)
Section TwoLevelMap.
Context {Digit Ref : Type}.
Variable equal_digit : Digit -> Digit -> bool.
Definition RadixEdit := ((Digit * Digit) * option Ref)%type.
Definition branch_edits (parent : Digit) (edits : list RadixEdit) :=
  map (fun d => (snd (fst d), snd d))
      (filter (fun d => equal_digit parent (fst (fst d))) edits).
Definition equal_path (a b : Digit * Digit) :=
  equal_digit (fst a) (fst b) && equal_digit (snd a) (snd b).

Theorem two_level_branch_matches_guarded (old : (Digit * Digit) -> option Ref) edits parent slot :
  batch equal_digit (fun child => old (parent, child)) (branch_edits parent edits) slot =
  batch equal_path old edits (parent, slot).
Proof.
  induction edits as [|[[high low] value] rest IH]; [reflexivity |].
  change (batch equal_digit (fun child => old (parent, child))
    (branch_edits parent (((high, low), value) :: rest)) slot =
    (if equal_digit parent high && equal_digit slot low then value
     else batch equal_path old rest (parent, slot))).
  unfold branch_edits at 1. cbn [filter fst].
  destruct (equal_digit parent high); cbn [map batch andb fst snd];
    fold (branch_edits parent rest); [now destruct (equal_digit slot low) | exact IH].
Qed.

Theorem detached_empty_two_levels_match_guarded edits parent slot :
  flat_children equal_digit (branch_edits parent edits) slot =
  batch equal_path empty edits (parent, slot).
Proof.
  rewrite detached_empty_flat_matches_guarded.
  exact (two_level_branch_matches_guarded empty edits parent slot).
Qed.

(* A nonempty edit group needs an authenticated child (or a proved empty
   child slot). A parent with no edits does not need its child captured. *)
Definition captured_branch (current : bool) (old : (Digit * Digit) -> option Ref)
    (captured : option (Digit -> option Ref)) edits parent slot :=
  if current then
    match branch_edits parent edits with
    | [] => Some (old (parent, slot))
    | group => option_map (fun node => batch equal_digit node group slot) captured
    end
  else None.

Theorem detached_committed_two_levels_match_guarded old captured edits parent slot :
  captured = Some (fun child => old (parent, child)) ->
  captured_branch true old captured edits parent slot =
  Some (batch equal_path old edits (parent, slot)).
Proof.
  intros ->. rewrite <- two_level_branch_matches_guarded.
  unfold captured_branch. now destruct (branch_edits parent edits).
Qed.

Theorem detached_two_levels_need_only_touched_child old edits parent slot :
  branch_edits parent edits = [] ->
  captured_branch true old None edits parent slot = Some (old (parent, slot)).
Proof. intro H. unfold captured_branch. now rewrite H. Qed.

Theorem detached_two_levels_refuse_missing_or_stale_child current old captured edits parent slot :
  current = false \/ (captured = None /\ branch_edits parent edits <> []) ->
  captured_branch current old captured edits parent slot = None.
Proof.
  intros [-> | [-> Touched]]; [reflexivity |].
  unfold captured_branch. destruct current; [|reflexivity].
  destruct (branch_edits parent edits); [contradiction | reflexivity].
Qed.
End TwoLevelMap.

(* An outer digit partitions the edits into the same two-level problems.
   An untouched outer slot has an empty group and keeps its old subtree. *)
Section ThreeLevelMap.
Context {Digit Ref : Type}.
Variable equal_digit : Digit -> Digit -> bool.
Definition OuterEdit := ((Digit * (Digit * Digit)) * option Ref)%type.
Definition outer_edits top (edits : list OuterEdit) :=
  map (fun d => (snd (fst d), snd d))
    (filter (fun d => equal_digit top (fst (fst d))) edits).
Definition equal_three (a b : Digit * (Digit * Digit)) :=
  equal_digit (fst a) (fst b) && equal_path equal_digit (snd a) (snd b).

Theorem three_level_branch_matches_guarded
    (old : (Digit * (Digit * Digit)) -> option Ref) edits top middle low :
  batch equal_digit (fun child => old (top, (middle, child)))
    (branch_edits equal_digit middle (outer_edits top edits)) low =
  batch equal_three old edits (top, (middle, low)).
Proof.
  rewrite (two_level_branch_matches_guarded equal_digit (fun path => old (top, path))).
  induction edits as [|[[high path] value] rest IH]; [reflexivity |].
  change (batch (equal_path equal_digit) (fun path => old (top, path))
    (outer_edits top (((high, path), value) :: rest)) (middle, low) =
    (if equal_digit top high && equal_path equal_digit (middle, low) path then value
     else batch equal_three old rest (top, (middle, low)))).
  unfold outer_edits at 1. cbn [filter fst].
  destruct (equal_digit top high); cbn [map batch andb fst snd];
    fold (outer_edits top rest);
    [now destruct (equal_path equal_digit (middle, low) path) | exact IH].
Qed.
End ThreeLevelMap.

(* At most one node per edited path at each level below the root.
   Sharing a prefix or encountering an absent branch only reduces this. *)
Theorem three_level_capture_budget leaves upper lower :
  leaves <= 4 -> upper <= leaves -> lower <= leaves ->
  1 + upper + lower <= 9.
Proof. lia. Qed.

(* Sorted dirty leaf indices yield consecutive runs at each prefix depth.
   A committed node is loaded for a run only when its path exists. *)
Fixpoint prefix_runs (previous : option nat) (prefixes : list nat) : list nat :=
  match prefixes with
  | [] => []
  | prefix :: rest =>
      let runs := prefix_runs (Some prefix) rest in
      match previous with
      | Some last => if Nat.eqb last prefix then runs else prefix :: runs
      | None => prefix :: runs
      end
  end.

Lemma prefix_filter_length (present : nat -> bool) prefixes :
  length (filter present prefixes) <= length prefixes.
Proof. induction prefixes as [|p rest IH]; simpl; [lia | destruct (present p); simpl; lia]. Qed.

(* One row per depth below the root. The presence test includes all
   ancestors, so a missing parent contributes no descendant captures. *)
Fixpoint prefix_cost rows :=
  match rows with
  | [] => 0
  | prefixes :: rest => length (prefix_runs None prefixes) + prefix_cost rest
  end.

Fixpoint present_prefix_cost (present : nat -> nat -> bool) depth rows :=
  match rows with
  | [] => 0
  | prefixes :: rest => length (filter (present depth) (prefix_runs None prefixes))
      + present_prefix_cost present (S depth) rest
  end.

Lemma present_prefix_cost_le present depth rows :
  present_prefix_cost present depth rows <= prefix_cost rows.
Proof.
  revert depth. induction rows as [|prefixes rest IH]; intro depth; simpl; [lia |].
  specialize (IH (S depth)).
  pose proof (prefix_filter_length (present depth) (prefix_runs None prefixes)). lia.
Qed.

Theorem deep_prefix_budget_bounds_capture present rows :
  prefix_cost rows <= 8 -> 1 + present_prefix_cost present 0 rows <= 9.
Proof. pose proof (present_prefix_cost_le present 0 rows). lia. Qed.

(* With no predecessor, none of the recursive groups can request an old
   node. New nodes are confined to the same groups; pruning can only drop
   nodes. Charge one more for the possible root even if all edits are holes. *)
Theorem first_deep_map_needs_no_capture_and_bounds_encoding rows emitted :
  prefix_cost rows <= 8 ->
  present_prefix_cost (fun _ _ => false) 0 rows = 0 /\
  1 + present_prefix_cost emitted 0 rows <= 9.
Proof.
  intros Fits; split; [|now apply deep_prefix_budget_bounds_capture].
  clear Fits.
  assert (NoNodes : forall keys, filter (fun _ : nat => false) keys = []).
  { induction keys; simpl; auto. }
  assert (Empty : forall depth, present_prefix_cost (fun _ _ => false) depth rows = 0).
  { induction rows as [|prefixes rest IH]; intro depth; simpl; [reflexivity |].
    now rewrite NoNodes, IH. }
  apply Empty.
Qed.

(* The Pool batch verifies dependencies before publication begins. An uncertain
   write ends this owner; recovery may select either complete root, never the
   new root over failed preparation. Device barriers are assumed, not proved. *)
Inductive preparation := PrepareFailed | Prepared.
Inductive root_effect := RootFailed | RootUnknown | RootDurable.
Inductive step := RetainOld | Fence | Acknowledge.
Definition complete prepare publish :=
  match prepare, publish with
  | PrepareFailed, _ => RetainOld
  | Prepared, RootFailed => RetainOld
  | Prepared, RootUnknown => Fence
  | Prepared, RootDurable => Acknowledge
  end.
Theorem ack_requires_both prepare publish :
  complete prepare publish = Acknowledge ->
  prepare = Prepared /\ publish = RootDurable.
Proof. destruct prepare, publish; discriminate || auto. Qed.
Theorem uncertain_publication_fences : complete Prepared RootUnknown = Fence.
Proof. reflexivity. Qed.

(* The semantic root is another immutable dependency. Giving it the same
   verifier as payload and map nodes does not make it the selection point.
   Pool-wide authority may have unbound pending writes of its own. *)
Definition seal (graph semantic pool_authority : bool) (publish : root_effect) :=
  complete (if graph && semantic && pool_authority then Prepared else PrepareFailed)
    publish.

Theorem one_prepare_ack_requires_all_dependencies graph semantic authority publish :
  seal graph semantic authority publish = Acknowledge ->
  graph = true /\ semantic = true /\ authority = true /\ publish = RootDurable.
Proof. destruct graph, semantic, authority, publish; discriminate || auto. Qed.

Theorem one_prepare_never_selects_after_bad_semantic graph authority publish :
  seal graph false authority publish = RetainOld.
Proof. destruct graph; reflexivity. Qed.

Theorem one_prepare_keeps_uncertain_publication_fenced :
  seal true true true RootUnknown = Fence.
Proof. reflexivity. Qed.

Definition select_detached (same_predecessor capacity graph semantic : bool)
    (publish : root_effect) :=
  if same_predecessor && capacity then seal graph semantic true publish else RetainOld.

Theorem detached_map_cannot_publish_after_stale_or_no_space same capacity graph semantic publish :
  same = false \/ capacity = false ->
  select_detached same capacity graph semantic publish = RetainOld.
Proof. intros [-> | ->]; [reflexivity | now destruct same]. Qed.

(* The volume handle supplies the generation and map of the successor.
   Equal predecessor inputs give the same deterministic semantic object;
   preparation grants no authority to make that object reachable. *)
Section SemanticObject.
Context {Predecessor Map Object : Type}.
Variable encode_next : Predecessor -> Map -> Object.

Theorem detached_semantic_object_matches_live captured live map :
  captured = live -> encode_next captured map = encode_next live map.
Proof. now intros ->. Qed.
End SemanticObject.

Theorem detached_semantic_object_needs_live_selection same capacity graph semantic publish :
  select_detached same capacity graph semantic publish = Acknowledge ->
  same = true /\ capacity = true /\ graph = true /\ semantic = true /\ publish = RootDurable.
Proof. destruct same, capacity, graph, semantic, publish; discriminate || auto. Qed.

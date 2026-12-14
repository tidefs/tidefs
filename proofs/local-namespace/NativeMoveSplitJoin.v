(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import NativeManifestSplit.
Import ListNotations.

(* The first shared ancestor has two distinct slots in key order. The
   three sibling lists are from that authenticated page, not dirty input.
   Lower leaf edits and every ancestor frame have already been checked
   against the same immutable selected view. This model does not decode
   or authenticate media, nor decide where a leaf must rebalance. *)
Record fork := Fork {
  fork_view : nat;
  before : list node; first_ref : nat;
  between : list node; second_ref : nat;
  after : list node
}.
Record edit := Edit {
  edit_view : nat; predecessor : nat;
  ancestors : list frame; leaf : parts
}.

Definition same chosen p a b :=
  (fork_view p =? chosen) && (edit_view a =? chosen) && (edit_view b =? chosen) &&
  (predecessor a =? first_ref p) && (predecessor b =? second_ref p) &&
  negb (first_ref p =? second_ref p).

Definition old_slots p := length (before p) + 1 + length (between p) + 1 + length (after p).
Definition splice p a b := before p ++ pages a ++ between p ++ pages b ++ after p.

Definition funded a b (top : list frame) :=
  2 * S (length (ancestors a)) + 2 * S (length (ancestors b)) + 2 * S (length top) + 1.

(* A lower root split is carried as two child pages, not promoted into its
   own extra root. Only the common output root can need promotion. *)
Definition unpromoted cap e :=
  let '(res, count) := stage cap (ancestors e) (leaf e) in
  (res, count - if weight res =? 2 then 1 else 0).

Definition combine cap p a b top :=
  let '(pa, ca) := unpromoted cap a in
  let '(pb, cb) := unpromoted cap b in
  let '(pc, cc) := stage cap top (repack cap (splice p pa pb)) in
  (promote pc, ca + cb + cc).

Definition plan chosen cap credit p a b top :=
  if same chosen p a b && (2 <=? cap) && (old_slots p <=? cap) &&
     (funded a b top <=? credit)
  then Some (combine cap p a b top) else None.

Theorem plan_admits_exact_predecessors chosen cap credit p a b top result :
  plan chosen cap credit p a b top = Some result ->
  fork_view p = chosen /\ edit_view a = chosen /\ edit_view b = chosen /\
  predecessor a = first_ref p /\ predecessor b = second_ref p /\
  first_ref p <> second_ref p /\ 2 <= cap /\ old_slots p <= cap /\ funded a b top <= credit.
Proof.
  unfold plan. destruct (_ && _ && _ && _) eqn:E; try discriminate.
  unfold same in E. rewrite !andb_true_iff, negb_true_iff, Nat.eqb_neq, !Nat.eqb_eq, !Nat.leb_le in E. tauto.
Qed.

(* The old sibling references, including those with equal decoded rows,
   appear unchanged and in their old order in the composed root. *)
Definition cold_join p a b :=
  flat_map atoms (before p) ++ cold_splice (ancestors a) (flat_map atoms (children (leaf a))) ++
  flat_map atoms (between p) ++ cold_splice (ancestors b) (flat_map atoms (children (leaf b))) ++
  flat_map atoms (after p).

Theorem combined_root_matches_cold cap p a b top :
  atoms (fst (combine cap p a b top)) = cold_splice top (cold_join p a b).
Proof.
  unfold combine, unpromoted, cold_join.
  pose proof (staged_root_matches_cold cap (ancestors a) (leaf a)) as A.
  pose proof (staged_root_matches_cold cap (ancestors b) (leaf b)) as B.
  destruct (stage cap (ancestors a) (leaf a)) as [pa ca],
           (stage cap (ancestors b) (leaf b)) as [pb cb].
  cbn in A, B. rewrite promoted_atoms in A, B.
  pose proof (insert_and_split_matches_cold cap top (splice p pa pb)) as C.
  destruct (stage cap top (repack cap (splice p pa pb))) as [pc cc].
  cbn [fst] in C |- *. rewrite C. unfold splice. now rewrite !flat_map_app, !pages_atoms, A, B.
Qed.

Theorem admitted_plan_matches_cold chosen cap credit p a b top result :
  plan chosen cap credit p a b top = Some result ->
  atoms (fst result) = cold_splice top (cold_join p a b).
Proof.
  unfold plan. destruct (_ && _ && _ && _); try discriminate.
  intros H; inversion H; apply combined_root_matches_cold.
Qed.

Theorem combined_root_fits cap p a b top :
  2 <= cap -> old_slots p <= cap -> Forall (within cap) top ->
  exists cs, fst (combine cap p a b top) = Page cs /\ fits cap cs.
Proof.
  intros Cap Old Top. unfold combine, unpromoted.
  destruct (stage cap (ancestors a) (leaf a)) as [pa ca],
           (stage cap (ancestors b) (leaf b)) as [pb cb].
  assert (Packed : packed cap (repack cap (splice p pa pb))).
  { apply repack_capacity_two; [exact Cap|].
    pose proof (at_most_two pa). pose proof (at_most_two pb).
    unfold splice, old_slots, weight in *. rewrite !length_app. lia. }
  pose proof (promoted_root_capacity cap top _ Cap Packed Top) as P.
  destruct (stage cap top (repack cap (splice p pa pb))); exact P.
Qed.

Lemma staged_cost_without_promotion cap path p :
  snd (stage cap path p) <= 2 * S (length path) +
    if weight (fst (stage cap path p)) =? 2 then 1 else 0.
Proof.
  revert p. induction path as [|f rest IH]; intro p; pose proof (at_most_two p).
  - cbn [stage fst snd length]. destruct (weight p =? 2); lia.
  - specialize (IH (push cap f p)). cbn [stage length].
    destruct (stage cap rest (push cap f p)); simpl in *; lia.
Qed.

Theorem combined_cost_bounded cap p a b top :
  snd (combine cap p a b top) <= funded a b top.
Proof.
  unfold combine, unpromoted, funded.
  pose proof (staged_cost_without_promotion cap (ancestors a) (leaf a)) as A.
  pose proof (staged_cost_without_promotion cap (ancestors b) (leaf b)) as B.
  destruct (stage cap (ancestors a) (leaf a)) as [pa ca],
           (stage cap (ancestors b) (leaf b)) as [pb cb].
  pose proof (staged_pages_bound cap top (repack cap (splice p pa pb))) as C.
  destruct (stage cap top (repack cap (splice p pa pb))) as [pc cc].
  cbn in *. lia.
Qed.

Corollary admitted_plan_stays_within_credit chosen cap credit p a b top result :
  plan chosen cap credit p a b top = Some result -> snd result <= credit.
Proof.
  intro H. pose proof (plan_admits_exact_predecessors _ _ _ _ _ _ _ _ H) as V.
  unfold plan in H. destruct (_ && _ && _ && _); try discriminate.
  inversion H; subst. pose proof (combined_cost_bounded cap p a b top). intuition lia.
Qed.

Definition sample_fork := Fork 9 [] 31 [] 32 [].
Definition sample_left := Edit 9 31 [] (Two [Row 1] [Row 2; Row 3]).
Definition sample_right := Edit 9 32 [] (Two [Row 4] [Row 5; Row 6]).
Definition sample_top : list frame := [([], [Retained 44 [7]])].

Example split_through_shared_parent_and_root :
  match plan 9 2 9 sample_fork sample_left sample_right sample_top with
  | Some (root, count) => (atoms root, count)
  | None => ([], 0)
  end = ([Binding 1; Binding 2; Binding 3; Binding 4; Binding 5; Binding 6; Sealed 44 [7]], 9).
Proof. reflexivity. Qed.

Example no_partial_plan_with_one_page_missing :
  plan 9 2 8 sample_fork sample_left sample_right sample_top = None.
Proof. reflexivity. Qed.

Example no_plan_from_stale_view_or_wrong_reference :
  plan 10 2 9 sample_fork sample_left sample_right sample_top = None /\
  plan 9 2 9 sample_fork sample_right sample_left sample_top = None.
Proof. split; reflexivity. Qed.

Example no_plan_from_duplicate_reference :
  plan 9 2 9 (Fork 9 [] 31 [] 31 []) sample_left sample_left sample_top = None.
Proof. reflexivity. Qed.

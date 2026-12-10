(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List Bool.Bool Lia.
Import ListNotations.

(* Absolute ordinal ranges; a child is never selected by physical adjacency.
   The space of ordinals is bounded independently by admitted byte geometry. *)
Definition radix := 32.
Definition base span q := q / span * span.
Lemma contained span q : 0 < span -> base span q <= q < base span q + span.
Proof. unfold base;intros P;pose proof (Nat.div_mod q span ltac:(lia));pose proof (Nat.mod_upper_bound q span ltac:(lia));nia. Qed.
Theorem disjoint_same_level span a b : 0 < span -> base span a <> base span b ->
 forall q, ~ (base span a <= q < base span a + span /\ base span b <= q < base span b + span).
Proof.
 unfold base;intros Pos N q [[A B] [C D]].
 destruct (Nat.lt_trichotomy (a/span) (b/span)) as [L|[E|R]].
 - assert (H:(S (a/span))*span <= (b/span)*span) by (apply Nat.mul_le_mono_r;lia).
   rewrite Nat.mul_succ_l in H;lia.
 - congruence.
 - assert (H:(S (b/span))*span <= (a/span)*span) by (apply Nat.mul_le_mono_r;lia).
   rewrite Nat.mul_succ_l in H;lia.
Qed.
Theorem unchanged_range lo hi first last q :
 (hi <= first \/ last < lo) -> lo <= q < hi -> ~ (first <= q <= last).
Proof. lia. Qed.

(* Once the envelope is authenticated, the child walk validates every
   digit, even after finding the requested child. The seen predicate
   abstracts a membership test in the bitmap of byte-sized digits. *)
Section ReadChild.
  Context {Child : Type}.
  Definition mark (seen : nat -> bool) digit := fun i => (i =? digit) || seen i.

  Fixpoint unique_rows (seen : nat -> bool) (rows : list (nat * Child)) :=
    match rows with
    | [] => true
    | (digit, _) :: rest => if seen digit then false else unique_rows (mark seen digit) rest
    end.

  Fixpoint find_child target (rows : list (nat * Child)) :=
    match rows with
    | [] => None
    | (digit, child) :: rest => if target =? digit then Some child else find_child target rest
    end.

  Fixpoint checked_child (seen : nat -> bool) target (rows : list (nat * Child)) :=
    match rows with
    | [] => Some None
    | (digit, child) :: rest =>
        if seen digit then None else
        match checked_child (mark seen digit) target rest with
        | None => None
        | Some next => Some (if target =? digit then Some child else next)
        end
    end.

  Theorem checked_child_preserves_full_validation seen target rows :
    checked_child seen target rows =
    if unique_rows seen rows then Some (find_child target rows) else None.
  Proof.
    revert seen. induction rows as [|[digit child] rest IH]; intros seen; simpl; [reflexivity|].
    destruct (seen digit); [reflexivity|]. rewrite IH.
    now destruct (unique_rows (mark seen digit) rest).
  Qed.
End ReadChild.
Print Assumptions checked_child_preserves_full_validation.

(* The planner marks each live page as newly staged or carried. The root is
   always new. Reserving that many map frames leaves room for data and both
   pool leaves, assuming the writer's successful stage consumes one slot. *)
Definition map_frames plan := S (length (filter (fun x : bool => x) plan)).
Lemma count_staged plan : length (filter (fun x : bool => x) plan) <= length plan.
Proof. induction plan as [|b rest IH];cbn;[lia|destruct b;cbn;lia]. Qed.
Theorem reserve_for_publication plan data remaining :
 data + map_frames plan + 2 <= remaining ->
 map_frames plan + 2 <= remaining - data.
Proof. lia. Qed.

Definition page_touched lo hi (dirty : list (nat * nat)) :=
  existsb (fun '(first,last) => (first <? hi) && (lo <=? last)) dirty.
Theorem carry_disjoint lo hi dirty : page_touched lo hi dirty = false ->
 forall first last q, In (first,last) dirty -> lo <= q < hi -> ~ (first <= q <= last).
Proof.
 intros H first last q I A B.
 assert (E : page_touched lo hi dirty = true).
 { apply existsb_exists. exists (first,last). split; [exact I|].
   apply andb_true_iff; split; [apply Nat.ltb_lt|apply Nat.leb_le]; lia. }
 congruence.
Qed.
From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Set Printing Width 1000.
Redirect "volume-map-touched" Eval vm_compute in
  "dirty.iter().any(|r| end > *r.start() && start <= *r.end())".

Local Close Scope string_scope.

(* A shape-preserving overwrite changes the two possible adjacent logical
   chunks and nothing else. Each path includes its root and at most one
   frame per level; a shared parent can be staged once for both edits.
   These are logical-map and reservation properties, not media proofs. *)
Definition overwrite_pair {A} (prior : nat -> A) first a b q :=
  if q =? first then a else if q =? S first then b else prior q.

Theorem native_overwrite_exact A (prior : nat -> A) first a b q :
  (q = first -> overwrite_pair prior first a b q = a) /\
  (q = S first -> overwrite_pair prior first a b q = b) /\
  (q <> first -> q <> S first -> overwrite_pair prior first a b q = prior q).
Proof.
  unfold overwrite_pair; repeat split.
  - intros ->. now rewrite Nat.eqb_refl.
  - intros ->. assert (E : (S first =? first) = false) by (apply Nat.eqb_neq; lia).
    now rewrite E, Nat.eqb_refl.
  - intros P Q. apply Nat.eqb_neq in P,Q. now rewrite P,Q.
Qed.

Theorem native_shared_parent_keeps_both A (prior : nat -> A) span first a b :
  0 < span -> base span first = base span (S first) ->
  forall q, ~ (base span first <= q < base span first + span) ->
  overwrite_pair prior first a b q = prior q.
Proof.
  intros Pos Same q Out. destruct (native_overwrite_exact A prior first a b q) as [_ [_ C]].
  apply C; intros ->; apply Out.
  - now apply contained.
  - rewrite Same. now apply contained.
Qed.

Definition native_index_budget height := 2 * height + 5.
Theorem native_index_budget_covers_paths height data left right manifest admin :
  data <= 2 -> left <= height -> right <= height -> manifest <= 1 -> admin <= 2 ->
  data + left + right + manifest + admin <= native_index_budget height.
Proof. unfold native_index_budget; lia. Qed.

(* One validated, shape-preserving batch rewrites distinct data ordinals and
   their distinct radix pages. Each input level is the ordered projection
   of those ordinals onto page bases strictly below the manifest. Equality
   of adjacent bases is enough: a sorted projection never revisits a page.
   The manifest, catalog and allocator each cost one frame. *)
Fixpoint new_runs (prior : option nat) (xs : list nat) : nat :=
  match xs with
  | [] => 0
  | x :: tail =>
      (if match prior with Some p => p =? x | None => false end then 0 else 1)
      + new_runs (Some x) tail
  end.

Lemma runs_drop_shared prior x tail :
  new_runs prior (x :: x :: tail) = new_runs prior (x :: tail).
Proof. simpl. now rewrite Nat.eqb_refl. Qed.

Lemma runs_at_most_rows prior xs : new_runs prior xs <= List.length xs.
Proof.
  revert prior. induction xs as [|x xs IH]; intros prior; simpl; [lia|].
  pose proof (IH (Some x)). destruct prior as [p|]; [destruct (p =? x)|]; lia.
Qed.

Definition checkpoint_rows (chunks : list nat) levels :=
  List.length chunks + fold_right (fun level n => new_runs None level + n) 3 levels.

Definition admits_checkpoint frontier end_of_arena credits rows :=
  (rows <=? credits) && (frontier + rows <=? end_of_arena).

Theorem native_checkpoint_grant_exact frontier end_of_arena credits chunks levels :
  admits_checkpoint frontier end_of_arena credits (checkpoint_rows chunks levels) = true <->
  checkpoint_rows chunks levels <= credits /\
  frontier + checkpoint_rows chunks levels <= end_of_arena.
Proof. unfold admits_checkpoint. now rewrite andb_true_iff, !Nat.leb_le. Qed.

Theorem native_checkpoint_suffix_safe frontier end_of_arena credits chunks levels retained frame :
  admits_checkpoint frontier end_of_arena credits (checkpoint_rows chunks levels) = true ->
  retained < frontier -> frame < checkpoint_rows chunks levels ->
  retained < frontier + frame < end_of_arena.
Proof. rewrite native_checkpoint_grant_exact. lia. Qed.

Theorem native_checkpoint_two_paths height (chunks : list nat) levels :
  List.length chunks <= 2 -> List.length levels <= height ->
  Forall (fun level => List.length level <= 2) levels ->
  checkpoint_rows chunks levels <= native_index_budget height.
Proof.
  unfold checkpoint_rows, native_index_budget. intros Ch H L.
  assert (fold_right (fun level n => new_runs None level + n) 3 levels <= 2 * List.length levels + 3).
  { clear H. induction L as [|level tail S T IH]; simpl; [lia|].
    pose proof (runs_at_most_rows None level). lia. }
  lia.
Qed.

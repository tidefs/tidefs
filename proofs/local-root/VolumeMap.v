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

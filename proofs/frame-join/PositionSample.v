(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool NArith.NArith Lists.List Lia.
Require Import PositionRead.
Import ListNotations.
Local Open Scope N_scope.

(* The reads are ordered effects, not three simultaneously sampled wires.
   The same continuation program is interpreted on traces and emitted as Rust. *)
Inductive point := First | Middle | Last.
Definition part p := match p with Middle=>Low | _=>High end.
Section Program.
Context {W B R:Type} (get:point->(W->R)->R) (branch:B->R->R->R)
  (lt eq:W->W->B) (success:W->W->R) (retry:W->R) (regression:R).
Definition attempt floor := get First (fun first=>branch (lt first floor) regression
  (get Middle (fun lo=>get Last (fun last=>branch (lt last first) regression
    (branch (eq first last) (success first lo) (retry last)))))).
End Program.

Inductive result := Value (n:N) | Carry (next_floor:N) | Regressed | ReadError.
Definition history := list (option N). (* pre-edge value, or a refused/lost read *)
Definition fetch p (k:N->history->result) (xs:history) := match xs with
 | Some n::rest=>k (slice (part p) n) rest | _=>ReadError end.
Definition pair hi lo := hi*2^32+lo.
Definition sample := attempt fetch (fun (b:bool) x y=>if b then x else y) N.ltb N.eqb
  (fun hi lo _=>Value (pair hi lo)) (fun next _=>Carry next) (fun _=>Regressed).
Definition triple a b c : history := [Some a;Some b;Some c].

(* The cursor need not stand still at any point in the triple. Ordering,
   non-wrap and an unchanged incarnation are obligations of the caller. *)
Theorem ordered_sample : forall floor a b c, floor <= slice High a -> a<=b -> b<=c ->
  sample floor (triple a b c) = if N.eqb (slice High a) (slice High c)
    then Value b else Carry (slice High c).
Proof. intros floor a b c F AB BC. unfold sample,attempt,triple; cbn [fetch part].
  assert (M:slice High a<=slice High b) by (apply N.Div0.div_le_mono; exact AB).
  assert (N:slice High b<=slice High c) by (apply N.Div0.div_le_mono; exact BC).
  assert (A:(slice High a <? floor)=false) by (apply N.ltb_ge; exact F).
  assert (C:(slice High c <? slice High a)=false) by (apply N.ltb_ge; lia).
  rewrite A; cbn [fetch part]; rewrite C; destruct (slice High a =? slice High c) eqn:E; [|reflexivity].
  apply N.eqb_eq in E. assert (H:slice High a=slice High b) by lia. rewrite H.
  unfold slice,pair. rewrite N.mul_comm. now rewrite <- N.Div0.div_mod.
Qed.
Theorem reject_regression : forall floor a b c,
  (slice High a < floor \/ slice High c < slice High a) -> sample floor (triple a b c)=Regressed.
Proof. intros floor a b c H. unfold sample,attempt,triple; cbn [fetch part].
  destruct (slice High a <? floor) eqn:F; auto. apply N.ltb_ge in F.
  assert (C:(slice High c <? slice High a)=true) by (apply N.ltb_lt; lia). cbn [fetch part]. now rewrite C. Qed.
Theorem no_partial_value : forall floor xs, In None xs -> (length xs <= 3)%nat ->
  forall n, sample floor xs <> Value n.
Proof. intros floor [|[a|] [|[b|] [|[c|] rest]]] H L n; cbn [In] in H;
  try contradiction; unfold sample,attempt; cbn [fetch part]; try discriminate;
  try (destruct (slice High a <? floor); discriminate).
  destruct rest; simpl in *; [intuition discriminate|lia]. Qed.
Theorem pair_fits : forall hi lo, hi<2^32 -> lo<2^32 -> pair hi lo<2^64.
Proof. unfold pair; intros; change (hi * 4294967296 + lo < 18446744073709551616); lia. Qed.

(* The wrapper can return a value only from the middle edge of some actual
   attempt. Exhaustion and a regression never supply a fallback value. *)
Definition values := (N*N*N)%type.
Definition ordered (t:values) := let '(a,b,c):=t in a<=b /\ b<=c.
Definition middle (t:values) := let '(_,b,_):=t in b.
Fixpoint bounded fuel floor (ts:list values) : option N := match fuel,ts with
  | S k,(a,b,c)::rest => match sample floor (triple a b c) with
      | Value n=>Some n | Carry next=>bounded k next rest | _=>None end
  | _,_=>None end.
Definition budget := 3%nat.
Theorem bounded_observation : forall fuel ts floor n,
  Forall ordered ts -> bounded fuel floor ts=Some n ->
  In n (map middle (firstn fuel ts)).
Proof.
  induction fuel as [|k IH]; intros [|[[a b] c] rest] floor n H K; try discriminate.
  inversion H as [|t tail O OS]; subst. destruct O as [AB BC]. cbn [bounded] in K.
  destruct (N.le_gt_cases floor (slice High a)) as [F|F].
  - rewrite ordered_sample in K by assumption. destruct (slice High a =? slice High c).
    + inversion K; subst. now left.
    + right; eapply IH; eauto.
  - rewrite reject_regression in K by (left;lia). discriminate.
Qed.

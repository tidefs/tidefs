(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* The return-credit circuit. Only valid bits reset; an invalid cell's token
   has no meaning. Tokens are opaque: the only operation on them is equality. *)
From Coq Require Import Bool.Bool Arith.PeanoNat NArith.NArith Lists.List Sorting.Permutation.
Import ListNotations.

Inductive pin := Reset | Want | Ready | Valid0 | Valid1 | Response | Eq0 | Eq1.
Inductive expr := Inp (p : pin) | NotE (e : expr) | AndE (a b : expr) | OrE (a b : expr).
Coercion Inp : pin >-> expr.
Fixpoint eval (v : pin -> bool) (e : expr) : bool :=
  match e with Inp p => v p | NotE a => negb (eval v a)
  | AndE a b => eval v a && eval v b | OrE a b => eval v a || eval v b end.
Definition drained := NotE (OrE Valid0 Valid1).
Definition request := AndE (AndE Want (NotE Reset)) (NotE (AndE Valid0 Valid1)).
Definition issue := AndE request Ready.
Record cell_rule := Rule { capture : expr; next_valid : expr }.
Definition cell (valid add hit : expr) := Rule add (AndE (NotE Reset) (OrE add (AndE valid (NotE hit)))).
Definition hit0 := AndE (AndE Valid0 Response) Eq0.
Definition first := cell Valid0 (AndE issue (NotE Valid0)) hit0.
(* At most one obligation is discharged per reply, even for equal tokens. *)
Definition second := cell Valid1 (AndE issue Valid0) (AndE (AndE Response Eq1) (NotE hit0)).

Record edge := Edge { reset : bool; want : bool; ready : bool; issued_token : N;
                      response : bool; returned_token : N }.
Definition slot := (bool * N)%type.
Definition table := (slot * slot)%type.
Definition pins (s : table) (e : edge) (p : pin) :=
  match p with Reset => reset e | Want => want e | Ready => ready e
  | Valid0 => fst (fst s) | Valid1 => fst (snd s) | Response => response e
  | Eq0 => N.eqb (returned_token e) (snd (fst s))
  | Eq1 => N.eqb (returned_token e) (snd (snd s)) end.
Definition update (v : pin -> bool) (old fresh : N) r : slot :=
  (eval v (next_valid r), if eval v (capture r) then fresh else old).
Definition step (s : table) e : table :=
  let v := pins s e in
  (update v (snd (fst s)) (issued_token e) first,
   update v (snd (snd s)) (issued_token e) second).

(* Independent specification: a bag, represented by a list in no particular
   order. Capacity is sampled BEFORE the edge. A reply can remove only one
   already-issued token, never the token just issued on the same edge. *)
Fixpoint return_one (k : N) (xs : list N) : list N := match xs with
  | [] => [] | x::rest => if N.eqb k x then rest else x::return_one k rest end.
Definition ledger (xs : list N) e :=
  if reset e then [] else
  let rest := if response e then return_one (returned_token e) xs else xs in
  if want e && ready e && (length xs <? 2)%nat then issued_token e::rest else rest.
Definition entries (s : table) :=
  (if fst (fst s) then [snd (fst s)] else []) ++
  (if fst (snd s) then [snd (snd s)] else []).

Lemma one_edge : forall s e, Permutation (entries (step s e)) (ledger (entries s) e).
Proof.
  intros [[a x] [b y]] [rst w r t resp k].
  destruct rst,a,b,w,r,resp; cbn; try reflexivity;
    destruct (N.eqb k x), (N.eqb k y); cbn; try reflexivity; apply perm_swap.
Qed.

Lemma return_order k xs ys : Permutation xs ys ->
  Permutation (return_one k xs) (return_one k ys).
Proof.
  intro H; induction H; cbn; try reflexivity.
  - destruct (N.eqb k x); auto using perm_skip.
  - destruct (N.eqb k x) eqn:Ex, (N.eqb k y) eqn:Ey; try reflexivity; try apply perm_swap.
    apply N.eqb_eq in Ex; apply N.eqb_eq in Ey; subst; reflexivity.
  - etransitivity; eassumption.
Qed.
Lemma ledger_order xs ys e : Permutation xs ys -> Permutation (ledger xs e) (ledger ys e).
Proof.
  intro H; unfold ledger; destruct (reset e); [reflexivity|].
  rewrite (Permutation_length H); destruct (want e && ready e && (length ys <? 2)%nat);
    try apply perm_skip; destruct (response e); auto using return_order.
Qed.

Theorem credit_history : forall edges s owed,
  Permutation (entries s) owed ->
  Permutation (entries (fold_left step edges s)) (fold_left ledger edges owed).
Proof.
  induction edges as [|e es IH]; cbn; intros s owed H; [exact H|].
  apply IH; etransitivity; [apply one_edge|apply ledger_order; exact H].
Qed.

Theorem drained_iff_no_debt : forall edges x y e,
  let s := fold_left step edges ((false,x),(false,y)) in
  eval (pins s e) drained = true <-> fold_left ledger edges [] = [].
Proof.
  intros edges x y e s.
  pose proof (credit_history edges ((false,x),(false,y)) [] (Permutation_refl [])) as H.
  fold s in H. destruct s as [[a t] [b u]].
  apply Permutation_length in H. destruct a,b; cbn in *;
    destruct (fold_left ledger edges []) as [|h tl]; cbn in *; intuition discriminate.
Qed.

Theorem request_iff_room : forall s e,
  eval (pins s e) request = (want e && negb (reset e) && (length (entries s) <? 2)%nat).
Proof. intros [[[] x] [[] y]] [rst w r t resp k]; destruct rst,w; reflexivity. Qed.

Theorem reset_clears_validity : forall s e, reset e = true ->
  step s e = ((false, snd (fst s)), (false, snd (snd s))).
Proof. intros [[a x] [b y]] [[] w r t resp k]; cbn; intros; try discriminate; destruct w; reflexivity. Qed.

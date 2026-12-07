(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Strings.String Arith.PeanoNat ZArith Lia.
Require Import RootPublication.

(* Each input is a u64, viewed here as a natural. Zero is the absent-sector
   sentinel and is never a valid generation. The Rust routine also rejects
   an invalid zero tip rather than relying on a verifier precondition. *)
Inductive predicate := PositiveTip | FirstTip | EvenPrior | EvenMatches | OddMatches.
Inductive rule := Yield (b : bool) | Branch (p : predicate) (yes no : rule).
Definition guard := Branch PositiveTip
  (Branch FirstTip (Yield true)
     (Branch EvenPrior (Branch EvenMatches (Yield true) (Yield false))
                       (Branch OddMatches (Yield true) (Yield false)))) (Yield false).

Fixpoint eval (test : predicate -> bool) (r : rule) : bool :=
  match r with Yield b => b | Branch p yes no => if test p then eval test yes else eval test no end.
Definition model (tip even odd : nat) := eval (fun p => match p with
  | PositiveTip => 0 <? tip | FirstTip => tip =? 1 | EvenPrior => (tip - 1) mod 2 =? 0
  | EvenMatches => even =? tip - 1 | OddMatches => odd =? tip - 1 end) guard.

Lemma parity g : Nat.odd g = negb (g mod 2 =? 0).
Proof.
  pose proof (Nat.div_mod g 2 ltac:(lia)) as D.
  pose proof (Nat.mod_upper_bound g 2 ltac:(lia)) as B.
  destruct (Nat.odd g) eqn:O.
  - apply Nat.odd_spec in O. destruct O as [i E].
    destruct (g mod 2 =? 0) eqn:M; [apply Nat.eqb_eq in M; lia|reflexivity].
  - assert (Nat.even g = true) as E by (rewrite <- Nat.negb_odd, O; reflexivity).
    apply Nat.even_spec in E. destruct E as [i E].
    destruct (g mod 2 =? 0) eqn:M; [reflexivity|apply Nat.eqb_neq in M; lia].
Qed.

(* Valid disk observations map to positive generations; even/odd choose the
   exact predecessor primary. We never infer a witness from its backup. *)
Theorem guard_refines d g : model (S (S g))
    (generation (d false Primary)) (generation (d true Primary)) =
    may_rotate d (Some (S g)).
Proof.
  unfold model, guard, eval, may_rotate, rotate_with.
  replace (S (S g) - 1) with (S g) by lia.
  assert ((S (S g) =? 1) = false) as F by (apply Nat.eqb_neq; lia).
  assert ((0 <? S (S g)) = true) as T by (apply Nat.ltb_lt; lia).
  rewrite F, T, parity. destruct (S g mod 2 =? 0)%nat; cbn [negb].
  - destruct (d false Primary) as [| |n]; cbn [generation]; try reflexivity.
    now destruct (n =? S g).
  - destruct (d true Primary) as [| |n]; cbn [generation]; try reflexivity.
    now destruct (n =? S g).
Qed.
Theorem disallows_unwitnessed_torn_backup d g : model (S (S g))
    (generation (d false Primary)) (generation (d true Primary)) = true <->
    candidate (publish d (S (S (S g))) (AtBackup Torn) (Nat.odd (S (S (S g))))) = Some (S g).
Proof. rewrite guard_refines. apply rotation_exact. Qed.
Theorem special_cases even odd : model 0 even odd = false /\ model 1 even odd = true.
Proof. split; reflexivity. Qed.

(* The checked target subset has mathematical integers, not executable
   machine arithmetic. Subtraction is exposed only after the positive test. *)
Inductive integer := Tip | Even | Odd | Lit (z : Z) | Sub (a b : integer) | ModTwo (a : integer).
Inductive expr := Const (b : bool) | Eq (a b : integer) | Lt (a b : integer)
                | If (p yes no : expr).
Definition lower_test p := match p with
  | PositiveTip => Lt (Lit 0) Tip | FirstTip => Eq Tip (Lit 1)
  | EvenPrior => Eq (ModTwo (Sub Tip (Lit 1))) (Lit 0)
  | EvenMatches => Eq Even (Sub Tip (Lit 1))
  | OddMatches => Eq Odd (Sub Tip (Lit 1)) end.
Fixpoint lower r := match r with
  | Yield b => Const b
  | Branch p yes no => If (lower_test p) (lower yes) (lower no) end.
Section Target.
Context (tip even odd : Z).
Fixpoint eval_integer x : Z := match x with
  | Tip => tip | Even => even | Odd => odd | Lit z => z
  | Sub a b => eval_integer a - eval_integer b
  | ModTwo a => eval_integer a mod 2 end%Z.
Fixpoint eval_expr e := match e with
  | Const b => b | Eq a b => Z.eqb (eval_integer a) (eval_integer b)
  | Lt a b => Z.ltb (eval_integer a) (eval_integer b)
  | If p yes no => if eval_expr p then eval_expr yes else eval_expr no end.
End Target.

Lemma eqb_nat_as_int a b : Z.eqb (Z.of_nat a) (Z.of_nat b) = Nat.eqb a b.
Proof.
  destruct (Nat.eqb a b) eqn:E.
  - apply Nat.eqb_eq in E. subst. apply Z.eqb_refl.
  - apply Z.eqb_neq. apply Nat.eqb_neq in E. lia.
Qed.

Theorem lowering_preserves_guard tip even odd :
  eval_expr (Z.of_nat tip) (Z.of_nat even) (Z.of_nat odd) (lower guard) = model tip even odd.
Proof.
  destruct tip as [|[|prior]]; try reflexivity.
  assert ((0 <? S (S prior)) = true) as P by (apply Nat.ltb_lt; lia).
  assert ((S (S prior) =? 1) = false) as F by (apply Nat.eqb_neq; lia).
  assert (Z.ltb 0 (Z.of_nat (S (S prior))) = true) as ZP by (apply Z.ltb_lt; lia).
  assert (Z.eqb (Z.of_nat (S (S prior))) 1 = false) as ZF by (apply Z.eqb_neq; lia).
  cbn [guard lower lower_test eval_expr eval_integer model eval].
  rewrite P, F, ZP, ZF.
  replace (Z.of_nat (S (S prior)) - 1)%Z with (Z.of_nat (S (S prior) - 1)) by lia.
  pose proof (Nat2Z.inj_mod (S (S prior) - 1) 2) as M.
  change (Z.of_nat ((S (S prior) - 1) mod 2) = (Z.of_nat (S (S prior) - 1) mod 2)%Z) in M.
  rewrite <- M.
  change 0%Z with (Z.of_nat 0).
  repeat rewrite eqb_nat_as_int. reflexivity.
Qed.

Local Open Scope string_scope.
Fixpoint render_int x := match x with
  | Tip => "tip as int" | Even => "even as int" | Odd => "odd as int"
  | Lit 0 => "0" | Lit 1 => "1" | Lit _ => "INVALID_LITERAL"
  | Sub a b => "(" ++ render_int a ++ " - " ++ render_int b ++ ")"
  | ModTwo a => "(" ++ render_int a ++ " % 2)" end.
Fixpoint render e := match e with
  | Const true => "true" | Const false => "false"
  | Eq a b => render_int a ++ " == " ++ render_int b
  | Lt a b => render_int a ++ " < " ++ render_int b
  | If p a b => "if " ++ render p ++ " { " ++ render a ++ " } else { " ++ render b ++ " }" end.
Set Printing Width 1000.
Redirect "rotation-spec" Eval vm_compute in (render (lower guard)).

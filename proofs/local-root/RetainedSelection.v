(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.Bool List PeanoNat Sorting.Permutation Lia.
Require Import RootPublication.
Import ListNotations.

(* Generation is nonzero by construction. Digest tokens represent equality,
   not a proof of authentication. Sector decoding precedes this boundary. *)
Record descriptor := Desc { index : nat; digest : nat; parent : nat }.
Definition gen r := S (index r).
Inductive decoded := EmptySlot | BadSlot | Good (r : descriptor).
Definition project x := match x with EmptySlot => Blank | BadSlot => Damaged | Good r => Valid (gen r) end.
Definition projection a b : pair := fun c => match c with Primary => project a | Backup => project b end.

(* A decision over bindings a=primary, b=backup. From these same terms the
   emitter produces a Rust match returning the actual records, not just tags. *)
Inductive shape := E | D | G.
Definition shape_of s := match s with EmptySlot=>E | BadSlot=>D | Good _=>G end.
Inductive test := SameGeneration | SameDigest | BackupTwoAhead.
Inductive keep := Refuse | Neither | LeftOnly | RightOnly | Both.
Inductive rule := Yield (k : keep) | Branch (t : test) (yes no : rule).
Definition policy x y := match x,y with
| E,E => Yield Neither
| G,G => Branch SameGeneration (Branch SameDigest (Yield LeftOnly) (Yield Refuse))
                               (Branch BackupTwoAhead (Yield Both) (Yield Refuse))
| G,_ => Yield LeftOnly | _,G => Yield RightOnly | _,_ => Yield Refuse end.
Definition question t a b := match a,b with Good x,Good y => match t with
  | SameGeneration => gen x =? gen y | SameDigest => digest x =? digest y
  | BackupTwoAhead => gen x + 2 =? gen y end | _,_ => false end.
Definition result k a b : option (list descriptor) := match k,a,b with
  | Neither,_,_ => Some [] | LeftOnly,Good r,_ | RightOnly,_,Good r => Some [r]
  | Both,Good r,Good s => Some [r;s] | _,_,_ => None end.
Fixpoint run term a b := match term with Yield k => result k a b | Branch t yes no =>
  if question t a b then run yes a b else run no a b end.
Definition retain a b := run (policy (shape_of a) (shape_of b)) a b.
Definition peak (xs : list descriptor) := fold_right (fun x n => Nat.max (gen x) n) 0 xs.

Lemma retained_projects a b xs : retain a b = Some xs -> candidate (projection a b) = Some (peak xs).
Proof.
  destruct a as [| |a], b as [| |b]; cbn [retain run policy shape_of question result candidate projection project];
    try discriminate; try (intros [= <-]; unfold peak; cbn [fold_right]; rewrite ?Nat.max_0_r; reflexivity).
  destruct (gen a =? gen b) eqn:S; cbn [orb].
  - destruct (digest a =? digest b); try discriminate. intros [= <-].
    apply Nat.eqb_eq in S. unfold peak; cbn [fold_right]; rewrite S, Nat.max_id, Nat.max_0_r; reflexivity.
  - destruct (gen a + 2 =? gen b); try discriminate. intros [= <-].
    unfold peak; cbn [fold_right]; now rewrite Nat.max_0_r.
Qed.

Lemma peak_app a b : peak (a ++ b) = Nat.max (peak a) (peak b).
Proof. induction a as [|x a IH]; [reflexivity|].
  change (Nat.max (gen x) (peak (a++b)) = Nat.max (Nat.max (gen x) (peak a)) (peak b)).
  rewrite IH; apply Nat.max_assoc. Qed.
Lemma peak_permutation xs ys : Permutation xs ys -> peak xs = peak ys.
Proof.
  assert (cons_peak : forall h t, peak (h::t) = Nat.max (gen h) (peak t)) by reflexivity.
  induction 1; rewrite ?cons_peak in *; congruence || lia.
Qed.
Definition adjacent (links : descriptor -> descriptor -> bool) x y :=
  (gen x + 1 =? gen y) && (digest x =? parent y) && links x y.
Fixpoint chain (links : descriptor -> descriptor -> bool) xs := match xs with
  | x :: ((y::_) as tail) => adjacent links x y && chain links tail | _ => true end.
Lemma chain_tip links pre tip : chain links (pre ++ [tip]) = true -> peak (pre ++ [tip]) = gen tip.
Proof.
  induction pre as [|x pre IH]; [cbn [app peak fold_right]; rewrite Nat.max_0_r; auto|].
  destruct pre as [|y pre].
  - change (((gen x + 1 =? gen tip) && (digest x =? parent tip) && links x tip) && true = true ->
              Nat.max (gen x) (Nat.max (gen tip) 0) = gen tip).
    rewrite !Bool.andb_true_iff; intros [[[H _] _] _]; apply Nat.eqb_eq in H; lia.
  - change (adjacent links x y && chain links ((y::pre)++[tip]) = true ->
              Nat.max (gen x) (peak ((y::pre)++[tip])) = gen tip).
    rewrite Bool.andb_true_iff; intros [A C]; specialize (IH C).
    unfold adjacent in A; apply Bool.andb_true_iff in A as [A _]; apply Bool.andb_true_iff in A as [A _].
    apply Nat.eqb_eq in A.
    assert (gen y <= peak ((y::pre)++[tip])) by apply Nat.le_max_l. rewrite IH; lia.
Qed.

(* Sorting need only preserve the multiset. The verified chain itself proves
   the last record is the maximum. All subsequent frame/graph checks may
   refuse, but cannot select another tip. No trust in sort stability/order. *)
Definition projected_disk ep eb op ob : disk := fun odd => if odd then projection op ob else projection ep eb.
Theorem concrete_selection_refines ep eb op ob even odd pre tip links :
  retain ep eb = Some even -> retain op ob = Some odd ->
  Permutation (even ++ odd) (pre ++ [tip]) -> chain links (pre ++ [tip]) = true ->
  select (projected_disk ep eb op ob) = Some (gen tip).
Proof.
  intros A B P C; apply retained_projects in A, B.
  unfold select, projected_disk; rewrite A,B, <- peak_app, (peak_permutation _ _ P), (chain_tip _ _ _ C).
  reflexivity.
Qed.
Corollary concrete_no_acknowledged_rollback ep eb op ob even odd pre tip links floor :
  reachable (projected_disk ep eb op ob) floor ->
  retain ep eb = Some even -> retain op ob = Some odd ->
  Permutation (even ++ odd) (pre ++ [tip]) -> chain links (pre ++ [tip]) = true -> floor <= gen tip.
Proof. intros; eapply no_acknowledged_rollback; [eassumption|eapply concrete_selection_refines; eassumption]. Qed.

(* Completeness matters too: a selector that always refuses is not a correct
   implementation. This relation independently states what evidence to keep. *)
Inductive justified : decoded -> decoded -> list descriptor -> Prop :=
| unused : justified EmptySlot EmptySlot []
| primary_empty a : justified (Good a) EmptySlot [a]
| primary_bad a : justified (Good a) BadSlot [a]
| backup_empty b : justified EmptySlot (Good b) [b]
| backup_bad b : justified BadSlot (Good b) [b]
| mirrors a b : gen a = gen b -> digest a = digest b -> justified (Good a) (Good b) [a]
| rotation a b : gen a + 2 = gen b -> justified (Good a) (Good b) [a;b].
Theorem pair_exact a b xs : retain a b = Some xs <-> justified a b xs.
Proof.
  split.
  - destruct a as [| |a],b as [| |b]; cbn [retain run policy shape_of question result];
      try discriminate; try (intros [= <-]; constructor).
    destruct (gen a =? gen b) eqn:G.
    + destruct (digest a =? digest b) eqn:D; try discriminate. intros [= <-].
      apply mirrors; now apply Nat.eqb_eq.
    + destruct (gen a+2 =? gen b) eqn:R; try discriminate. intros [= <-].
      apply rotation; now apply Nat.eqb_eq.
  - intro J; destruct J; try reflexivity; cbn [retain run policy shape_of question result].
    + rewrite H,H0,!Nat.eqb_refl. reflexivity.
    + assert (N : (gen a =? gen b) = false) by (apply Nat.eqb_neq; lia).
      rewrite N,H,Nat.eqb_refl; reflexivity.
Qed.

(* Rust: checked_add(delta) == Some(rhs); overflow may never match rhs.
   Holds at any word width, including a descriptor at u64::MAX. *)
Definition checked_eq limit lhs delta rhs :=
  ((lhs + delta) <=? limit) && (lhs + delta =? rhs).
Lemma checked_eq_exact limit lhs delta rhs : rhs <= limit ->
  checked_eq limit lhs delta rhs = (lhs + delta =? rhs).
Proof.
  intro H; unfold checked_eq. destruct (lhs+delta =? rhs) eqn:E.
  - apply Nat.eqb_eq in E; rewrite E, (proj2 (Nat.leb_le _ _) H); reflexivity.
  - apply Bool.andb_false_r.
Qed.

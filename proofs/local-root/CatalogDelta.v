(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* One-to-one catalog bindings, NOT filesystem hard links. A key denotes
   the full canonical edge, not its hash. The two maps are the name index
   and the name field of the ID record. A missing key maps to None. *)
Definition table := nat -> option nat.
Definition endpoint_eq (a b : option nat) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Definition paired (f g : table) := forall x y, f x = Some y <-> g y = Some x.
Definition covers (keys : list nat) (old next : table) :=
  forall x, ~ In x keys -> old x = next x.

(* Check the new endpoint as well as removal of a displaced old endpoint.
   The write set can include unchanged keys. Repeat with the maps reversed. *)
Definition local (keys : list nat) (old next back : table) :=
  forall x, In x keys ->
    (forall y, next x = Some y -> back y = Some x) /\
    (forall y, old x = Some y -> next x <> Some y -> back y <> Some x).

Lemma extends_forward keys ids f g f' g' :
  paired f g -> covers keys f f' -> covers ids g g' ->
  local keys f f' g' -> local ids g g' f' ->
  forall x y, f' x = Some y -> g' y = Some x.
Proof.
  intros P F G L R x y edge.
  destruct (in_dec Nat.eq_dec x keys) as [changed|same].
  - exact (proj1 (L x changed) y edge).
  - rewrite <- (F x same) in edge. apply P in edge.
    destruct (in_dec Nat.eq_dec y ids) as [changed|kept].
    + destruct (endpoint_eq (g' y) (Some x)) as [E|E]; [exact E|].
      exfalso. apply (proj2 (R y changed) x edge E).
      rewrite <- (F x same). now apply P.
    + now rewrite <- (G y kept).
Qed.

Lemma check_pair keys f f' g' : paired f' g' -> local keys f f' g'.
Proof.
  intros P x _. split.
  - intros y. apply P.
  - intros y _ N E. apply N. now apply P.
Qed.
Lemma reverse_pair f g : paired f g -> paired g f.
Proof. unfold paired. intros P x y. symmetry. apply P. Qed.

Theorem check_exact keys ids f g f' g' :
  paired f g -> covers keys f f' -> covers ids g g' ->
  (local keys f f' g' /\ local ids g g' f' <-> paired f' g').
Proof.
  intros P F G. split.
  - intros [L R] x y. split.
    + exact (extends_forward _ _ _ _ _ _ P F G L R x y).
    + exact (extends_forward _ _ _ _ _ _ (reverse_pair _ _ P) G F R L y x).
  - intro Q. split; apply check_pair; [exact Q|now apply reverse_pair].
Qed.

(* Checking only the added forward edge and its inverse misses the old
   name that still points to this ID after a rename. *)
Definition stale (name : nat) := if name <=? 1 then Some 7 else None.
Definition moved (id : nat) := if id =? 7 then Some 1 else None.
Example stale_alias : stale 1 = Some 7 /\ moved 7 = Some 1 /\ ~ paired stale moved.
Proof. repeat split; try reflexivity. intro H. specialize (H 0 7). cbv in H. intuition discriminate. Qed.

(* The destination itself passes syntax validation. For each derived name
   record (extra path bytes, extra bytes in the last component of the new
   base). The latter includes a direct snapshot suffix; a slash adds zero
   there. Later components were already valid and are unchanged. *)
Definition suffix := (nat * nat)%type.
Definition join (x y : suffix) : suffix :=
  (Nat.max (fst x) (fst y), Nat.max (snd x) (snd y)).
Definition summary xs := fold_right join (0,0) xs.
Definition fits path component (extra : suffix) :=
  path + fst extra <= 4096 /\ component + snd extra <= 255.
Lemma join_exact p c x y : fits p c (join x y) <-> fits p c x /\ fits p c y.
Proof. unfold fits, join. cbn [fst snd]. lia. Qed.
Theorem summary_exact p c xs : fits p c (summary xs) <->
  fits p c (0,0) /\ Forall (fits p c) xs.
Proof.
  induction xs as [|x xs IH].
  - split; [intro P; split; [exact P|constructor]|tauto].
  - change (summary (x :: xs)) with (join x (summary xs)).
    rewrite join_exact, IH. split.
    + intros [X [B T]]. auto using Forall_cons.
    + intros [B T]. inversion T; auto.
Qed.
Theorem combine_children left right :
  summary (left ++ right) = join (summary left) (summary right).
Proof.
  induction left as [|x xs IH].
  - destruct (summary right) eqn:E. cbn [app]. rewrite E. reflexivity.
  - cbn [app]. change (summary (x :: (xs ++ right))) with (join x (summary (xs ++ right))).
    change (summary (x :: xs)) with (join x (summary xs)). rewrite IH.
    unfold join; cbn [fst snd]. f_equal; lia.
Qed.
Example direct_snapshot_limit : fits 254 254 (0,0) /\ ~ fits 254 254 (summary [(2,2)]).
Proof. rewrite summary_exact. unfold fits. cbn [fst snd]. split; [lia|].
  intros [_ H]. inversion H; subst. cbn [fst snd] in *. lia.
Qed.
Example descendant_limit : ~ fits 4095 1 (summary [(2,0)]).
Proof. unfold fits, summary, join. cbn [fst snd fold_right]. lia. Qed.

Print Assumptions check_exact.
Print Assumptions summary_exact.
Print Assumptions combine_children.

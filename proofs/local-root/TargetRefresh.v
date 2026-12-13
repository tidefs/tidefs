(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import TargetSearch.
Import ListNotations.

(* One class, stable domain tree and unique physical identities. A missing
   summary means descend, not zero capacity. A retained array must agree
   with its entire current subtree, even below a cached ancestor. *)
Inductive view :=
  | Leaf (id limit : nat)
  | Node (cap : nat) (l r : view) (limits : option (list nat)).

Fixpoint flat v := match v with
  | Leaf i n => Disk i n
  | Node c l r _ => Branch c (flat l) (flat r)
  end.
Fixpoint valid v : Prop := match v with
  | Leaf _ _ => True
  | Node _ l r xs => valid l /\ valid r /\
      match xs with None => True | Some a => index (flat v) a end
  end.

(* A complete price change references a path in the pinned roster. Reject
   a stale path or unexpected prior limit. Copy only the affected spine. *)
Section Change.
Variable id before after : nat.
Fixpoint change (path : list bool) v : option view := match path, v with
  | [], Leaf i n => if (i =? id) && (n =? before) then Some (Leaf i after) else None
  | false :: p, Node c l r _ => option_map (fun x => Node c x r None) (change p l)
  | true :: p, Node c l r _ => option_map (fun x => Node c l x None) (change p r)
  | _, _ => None
  end.

(* Reference walk by identity, independent of the supplied path. *)
Fixpoint replace t := match t with
  | Disk i n => Disk i (if i =? id then after else n)
  | Branch c l r => Branch c (replace l) (replace r)
  end.
Lemma other t : ~ In id (members t) -> replace t = t.
Proof.
  induction t as [i n|c l L r R]; simpl; intro H.
  - now rewrite (proj2 (Nat.eqb_neq _ _) (fun E => H (or_introl E))).
  - rewrite in_app_iff in H. now rewrite L, R by tauto.
Qed.
Lemma separate (a b : list nat) : NoDup (a ++ b) -> In id a -> ~ In id b.
Proof.
  intros U H. apply in_split in H as [x [y E]]. rewrite E, <- app_assoc in U.
  apply NoDup_remove_2 in U. intro B. apply U. apply in_or_app; right.
  now apply in_or_app; right.
Qed.
Theorem change_exact path v w : valid v -> NoDup (members (flat v)) ->
  change path v = Some w ->
  valid w /\ flat w = replace (flat v) /\ members (flat w) = members (flat v) /\
  In id (members (flat v)).
Proof.
  revert v w. induction path as [|dir p IH]; intros [i n|c l r a] w V U E;
    cbn [change] in E; try discriminate.
  - destruct ((i =? id) && (n =? before)) eqn:B; try discriminate.
    apply andb_true_iff in B as [I _]. apply Nat.eqb_eq in I; subst i.
    inversion E; subst. simpl. rewrite Nat.eqb_refl. auto.
  - destruct dir; discriminate.
  - destruct V as [L [R _]]. cbn [flat members] in U. destruct dir.
    + destruct (change p r) as [x|] eqn:C; try discriminate. inversion E; subst.
      destruct (IH r x R (NoDup_app_remove_l _ _ U) C) as [X [A [B I]]].
      assert (D : ~ In id (members (flat l))) by (intro H; exact (separate _ _ U H I)).
      cbn [valid flat members replace]. rewrite (other _ D), B, A, in_app_iff. auto.
    + destruct (change p l) as [x|] eqn:C; try discriminate. inversion E; subst.
      destruct (IH l x L (NoDup_app_remove_r _ _ U) C) as [X [A [B I]]].
      pose proof (separate _ _ U I) as D.
      cbn [valid flat members replace]. rewrite (other _ D), B, A, in_app_iff. auto.
Qed.
End Change.

Section Query.
Variable size : nat.
Variable prefer : tree -> nat -> nat.
Fixpoint count v := match v with
  | Leaf i n => slots size (Disk i n)
  | Node _ _ _ (Some xs) => hits size xs
  | Node c l r None => Nat.min c (count l + count r)
  end.
Lemma count_exact v : valid v -> count v = slots size (flat v).
Proof.
  induction v as [i n|c l L r R a]; [reflexivity|].
  intros [X [Y H]]. destruct a.
  - now apply indexed_count.
  - cbn [count slots flat]. now rewrite (L X), (R Y).
Qed.

(* Same preference on both paths. flat is the specification's logical
   branch, not a requirement to materialize the subtree to rank it. *)
Fixpoint choose (v : view) want {struct v} := match want, v with
  | 0, _ => []
  | _, Leaf i _ => [i]
  | _, Node _ l r _ =>
      let a := split_count want (count l) (count r) (prefer (flat v) want) in
      choose l a ++ choose r (want - a)
  end.
Theorem same_targets v want : valid v -> choose v want = pick size prefer (flat v) want.
Proof.
  revert want. induction v as [i n|c l L r R a]; intros [|want] V; try reflexivity.
  - symmetry. apply length_zero_iff_nil. apply (proj2 (exact_pick size prefer _ 0 (Nat.le_0_l _))).
  - destruct V as [X [Y _]]. cbn [choose flat pick].
    now rewrite (count_exact l X), (count_exact r Y), (L _ X), (R _ Y).
Qed.
Theorem exact_refusal v want : valid v ->
  (count v < want <-> ~ exists ids, legal size (flat v) ids /\ length ids = want).
Proof.
  intro V. rewrite (count_exact v V), <- Nat.nle_gt. split.
  - intros N [ids [H <-]]. apply N. now apply upper_bound.
  - intros N H. apply N. eexists. now apply (exact_pick size prefer).
Qed.
End Query.

(* Cap one, tied disks. A debit changes the chosen identity without
   changing any root size threshold. Decrementing the capped count lies. *)
Definition tied := Node 1 (Leaf 3 8) (Leaf 4 8) (Some [8]).
Example hidden_spare : count 8 tied = 1 /\ choose 8 (fun _ _ => 1) tied 1 = [3] /\
  match change 3 8 0 [false] tied with
  | Some v => count 8 v = 1 /\ choose 8 (fun _ _ => 1) v 1 = [4]
  | None => False
  end.
Proof. repeat split; reflexivity. Qed.
Example stale_path : change 3 8 0 [true] tied = None.
Proof. reflexivity. Qed.

Print Assumptions change_exact.
Print Assumptions count_exact.
Print Assumptions same_targets.
Print Assumptions exact_refusal.

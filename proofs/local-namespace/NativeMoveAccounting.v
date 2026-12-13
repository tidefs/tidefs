(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Sorting.Permutation.
Import ListNotations.

(* Logical projection of two different authenticated parents in one selected
   filesystem. Inode IDs below stand for exact identities including birth;
   name IDs stand for exact name equality. This is not a page encoding or an
   algorithm for locating or rewriting rows. Unrelated parents enter only
   the cold reference count, not the edit. The file is already a regular file. *)
Definition entries := list (nat * nat).
Fixpoint lookup (name : nat) (rows : entries) : option nat :=
  match rows with
  | [] => None
  | (n, i) :: rest => if name =? n then Some i else lookup name rest
  end.
Definition without name (rows : entries) : entries :=
  filter (fun e => negb (name =? fst e)) rows.

Definition plan old_parent new_parent old_name new_name inode
    (from to : entries) : option (entries * entries) :=
  if old_parent =? new_parent then None else
  match lookup old_name from, lookup new_name to with
  | Some found, None =>
      if inode =? found then Some (without old_name from, (new_name, inode) :: to)
      else None
  | _, _ => None
  end.

Theorem plan_guard p q a b i src dst src' dst' :
  plan p q a b i src dst = Some (src', dst') ->
  p <> q /\ lookup a src = Some i /\ lookup b dst = None /\
  src' = without a src /\ dst' = (b, i) :: dst.
Proof.
  unfold plan. destruct (p =? q) eqn:P; [discriminate|].
  destruct (lookup a src) as [found|] eqn:S; [|discriminate].
  destruct (lookup b dst) eqn:D; [discriminate|].
  destruct (i =? found) eqn:I; [|discriminate].
  apply Nat.eqb_neq in P. apply Nat.eqb_eq in I. subst found.
  intros [= <- <-]. auto.
Qed.

Theorem wrong_source_or_occupied_destination p q a b i src dst :
  p = q \/ lookup a src <> Some i \/ lookup b dst <> None ->
  plan p q a b i src dst = None.
Proof.
  intros Bad. destruct (plan p q a b i src dst) as [[s t]|] eqn:E; [|reflexivity].
  apply plan_guard in E. destruct E as [P [S [D _]]]. tauto.
Qed.

Lemma lookup_miss_iff name rows : lookup name rows = None <-> ~ In name (map fst rows).
Proof.
  induction rows as [|[n i] rest IH]; simpl; [tauto|].
  destruct (name =? n) eqn:N.
  - apply Nat.eqb_eq in N. subst. split; [discriminate|]. tauto.
  - apply Nat.eqb_neq in N. rewrite IH. intuition congruence.
Qed.

Lemma without_absent name rows : lookup name (without name rows) = None.
Proof.
  induction rows as [|[n i] rest IH]; simpl; [reflexivity|].
  destruct (name =? n) eqn:N; simpl; [assumption|]. now rewrite N.
Qed.

Lemma without_other name other rows : other <> name ->
    lookup other (without name rows) = lookup other rows.
Proof.
  intros Different. induction rows as [|[n i] rest IH]; simpl; [reflexivity|].
  destruct (name =? n) eqn:N; simpl.
  - apply Nat.eqb_eq in N. subst n. apply Nat.eqb_neq in Different. now rewrite Different.
  - destruct (other =? n); auto.
Qed.

Lemma filter_miss name rows : lookup name rows = None -> without name rows = rows.
Proof.
  induction rows as [|[n i] rest IH]; simpl; [reflexivity|].
  destruct (name =? n); [discriminate|]. intros H. now rewrite IH by exact H.
Qed.

(* Cold admission establishes unique names. Without that premise, deleting
   one name can remove more than one edge, breaking the counter delta. *)
Lemma once_removed name inode rows : NoDup (map fst rows) -> lookup name rows = Some inode ->
    Permutation rows ((name, inode) :: without name rows).
Proof.
  induction rows as [|[n i] rest IH]; simpl; [discriminate|].
  intros Unique Found. inversion Unique as [|? ? Absent Tail]; subst.
  destruct (name =? n) eqn:N; simpl in *.
  - apply Nat.eqb_eq in N. subst n. inversion Found; subst i.
    rewrite filter_miss; [reflexivity|]. now apply lookup_miss_iff.
  - eapply Permutation_trans; [apply perm_skip; now apply IH|apply perm_swap].
Qed.

Theorem selected_names_exact p q a b i src dst src' dst' :
  plan p q a b i src dst = Some (src', dst') ->
  lookup a src' = None /\ lookup b dst' = Some i /\
  (forall n, n <> a -> lookup n src' = lookup n src) /\
  (forall n, n <> b -> lookup n dst' = lookup n dst).
Proof.
  intro Planned. apply plan_guard in Planned. destruct Planned as [_ [_ [_ [-> ->]]]].
  split; [apply without_absent|]. split; [simpl; now rewrite Nat.eqb_refl|].
  split; [intros n H; now apply without_other|].
  intros n H. simpl. apply Nat.eqb_neq in H. now rewrite H.
Qed.

Definition cold_links (from to : entries) (unrelated : list nat) :=
  map snd from ++ map snd to ++ unrelated.

Theorem exact_cold_accounting p q a b i src dst src' dst' unrelated :
  NoDup (map fst src) -> plan p q a b i src dst = Some (src', dst') ->
  length src = S (length src') /\ length dst' = S (length dst) /\
  Permutation (cold_links src dst unrelated) (cold_links src' dst' unrelated).
Proof.
  intros Unique Planned. apply plan_guard in Planned.
  destruct Planned as [_ [Found [_ [-> ->]]]].
  pose proof (once_removed a i src Unique Found) as Removal.
  split; [now apply Permutation_length in Removal|]. split; [reflexivity|].
  unfold cold_links. simpl. eapply Permutation_trans.
  - apply Permutation_app_tail. exact (Permutation_map snd Removal).
  - simpl. apply Permutation_middle.
Qed.

Corollary no_inode_link_count_changes p q a b i src dst src' dst' unrelated inode :
  NoDup (map fst src) -> plan p q a b i src dst = Some (src', dst') ->
  count_occ Nat.eq_dec (cold_links src dst unrelated) inode =
  count_occ Nat.eq_dec (cold_links src' dst' unrelated) inode.
Proof.
  intros Unique Planned.
  destruct (exact_cold_accounting _ _ _ _ _ _ _ _ _ unrelated Unique Planned) as [_ [_ P]].
  now apply Permutation_count_occ.
Qed.

Theorem next_names_remain_unique p q a b i src dst src' dst' :
  NoDup (map fst src) -> NoDup (map fst dst) ->
  plan p q a b i src dst = Some (src', dst') ->
  NoDup (map fst src') /\ NoDup (map fst dst').
Proof.
  intros S D Planned. apply plan_guard in Planned.
  destruct Planned as [_ [Found [Vacant [-> ->]]]]. split.
  - pose proof (once_removed a i src S Found) as Removal.
    pose proof (Permutation_map fst Removal) as Names.
    pose proof (Permutation_NoDup Names S) as Unique. inversion Unique. assumption.
  - simpl. constructor; [now apply lookup_miss_iff|assumption].
Qed.

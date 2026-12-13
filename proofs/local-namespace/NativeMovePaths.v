(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import NativeMoveAccounting.
Import ListNotations.

(* Logical name order only; this does not prescribe a page encoding or a
   split policy. A reference represents the exact scoped record identity,
   including its digest. The read function represents checked decoding,
   not a lookup by an unauthenticated address. *)
Inductive page := Leaf (rows : entries) | Split (pivot left right : nat).
Inductive tree := Tip (id : nat) (rows : entries)
                | Fork (id pivot : nat) (left right : tree).

Definition root t := match t with Tip i _ | Fork i _ _ _ => i end.
Definition body t := match t with
  | Tip _ rows => Leaf rows
  | Fork _ p l r => Split p (root l) (root r)
  end.
Fixpoint flatten t := match t with
  | Tip _ rows => rows
  | Fork _ _ l r => flatten l ++ flatten r
  end.
Fixpoint height t := match t with
  | Tip _ _ => 1
  | Fork _ _ l r => S (Nat.max (height l) (height r))
  end.
Fixpoint partitioned t : Prop := match t with
  | Tip _ _ => True
  | Fork _ p l r =>
      Forall (fun row => fst row < p) (flatten l) /\
      Forall (fun row => p <= fst row) (flatten r) /\
      partitioned l /\ partitioned r
  end.

Definition reader := nat -> option page.
(* A fetch may miss or fail authentication. If it succeeds under the exact
   selected reference, it returns the admitted body, including both child
   bindings. Authenticity and completeness of the root handles are supplied
   by the shared manifest; neither is inferred from this walk. *)
Definition exact_at (read : reader) t :=
  forall p, read (root t) = Some p -> p = body t.
Fixpoint exact_tree read t : Prop := match t with
  | Tip _ _ => exact_at read t
  | Fork _ _ l r => exact_at read t /\ exact_tree read l /\ exact_tree read r
  end.

Inductive observation := Fault | Checked (value : option nat).

(* At most one fetch per level. Failed authentication and exhausted credit
   are faults, never negative observations for the request. *)
Fixpoint walk (read : reader) fuel name ref : observation * nat :=
  match fuel with
  | 0 => (Fault, 0)
  | S rem => match read ref with
    | None => (Fault, 1)
    | Some (Leaf rows) => (Checked (lookup name rows), 1)
    | Some (Split p l r) =>
        let '(answer, reads) := walk read rem name (if name <? p then l else r) in
        (answer, S reads)
    end
  end.

Lemma lookup_left name left right :
  lookup name (left ++ right) = match lookup name left with
  | Some i => Some i | None => lookup name right end.
Proof.
  induction left as [|[n i] rest IH]; simpl; [reflexivity|].
  destruct (name =? n); auto.
Qed.

Lemma outside_interval_misses name rows :
  Forall (fun row => fst row <> name) rows -> lookup name rows = None.
Proof.
  intros H. induction H as [|[n i] rest NE All IH]; simpl; [reflexivity|].
  simpl in NE. assert ((name =? n) = false) as Diff by (apply Nat.eqb_neq; congruence). now rewrite Diff.
Qed.

Lemma fork_cold pivot l r name :
  partitioned (Fork 0 pivot l r) ->
  lookup name (flatten (Fork 0 pivot l r)) =
  lookup name (flatten (if name <? pivot then l else r)).
Proof.
  simpl. intros [L [R _]]. rewrite lookup_left.
  destruct (name <? pivot) eqn:B.
  - apply Nat.ltb_lt in B. assert (lookup name (flatten r) = None) as Miss.
    { apply outside_interval_misses. rewrite Forall_forall in R |- *. intros x Hx.
      specialize (R x Hx). lia. }
    now destruct (lookup name (flatten l)); rewrite ?Miss.
  - apply Nat.ltb_ge in B. assert (lookup name (flatten l) = None) as Miss.
    { apply outside_interval_misses. rewrite Forall_forall in L |- *. intros x Hx.
      specialize (L x Hx). lia. }
    now rewrite Miss.
Qed.

Theorem checked_matches_cold read fuel name t v :
  partitioned t -> exact_tree read t ->
  fst (walk read fuel name (root t)) = Checked v -> v = lookup name (flatten t).
Proof.
  revert fuel. induction t as [id rows|id pivot l IL r IR]; intros [|fuel] P E H;
    try discriminate.
  - cbn [walk] in H. destruct (read (root (Tip id rows))) eqn:Y; [|discriminate].
    simpl in E. specialize (E _ Y). subst p. now inversion H.
  - pose proof (fork_cold pivot l r name P) as Cold.
    cbn [walk] in H. destruct (read (root (Fork id pivot l r))) eqn:Y; [|discriminate].
    destruct E as [At [EL ER]]. specialize (At _ Y). subst p.
    change (v = lookup name (flatten l ++ flatten r)).
    simpl in Cold. rewrite Cold. cbn [body] in H.
    destruct (name <? pivot) eqn:B; simpl in H |- *.
    + destruct (walk read fuel name (root l)) eqn:W.
      apply (IL fuel); [exact (proj1 (proj2 (proj2 P)))|assumption|].
      now rewrite W.
    + destruct (walk read fuel name (root r)) eqn:W.
      apply (IR fuel); [exact (proj2 (proj2 (proj2 P)))|assumption|].
      now rewrite W.
Qed.

Theorem walk_read_bound read fuel name ref : snd (walk read fuel name ref) <= fuel.
Proof.
  revert ref. induction fuel as [|fuel IH]; intros ref; [apply Nat.le_refl|].
  cbn [walk]. destruct (read ref) as [[rows|p l r]|]; [simpl; lia| |simpl; lia].
  specialize (IH (if name <? p then l else r)).
  destruct (walk read fuel name (if name <? p then l else r)); simpl in *; lia.
Qed.

(* These IDs describe the selected Pool/dataset view (including the
   owner/writer incarnation and raw frontier), not a directory name or
   number. The carrier supplies source and destination root references
   already bound to these exact parents in that view. No new caller token
   or media format is implied. *)
Definition admit selected captured read src dst old_name new_name inode sf df : bool * nat :=
  if selected =? captured then
    let '(s, sc) := walk read sf old_name src in
    let '(d, dc) := walk read df new_name dst in
    (match s, d with Checked (Some i), Checked None => inode =? i | _, _ => false end,
     sc + dc)
  else (false, 0).

Theorem foreign_view_reads_nothing selected captured read src dst a b i sf df :
  selected <> captured ->
  admit selected captured read src dst a b i sf df = (false, 0).
Proof. unfold admit. intros NE. apply Nat.eqb_neq in NE. now rewrite NE. Qed.

Theorem fault_never_authorizes selected captured read src dst a b i sf df :
  fst (walk read sf a src) = Fault \/ fst (walk read df b dst) = Fault ->
  fst (admit selected captured read src dst a b i sf df) = false.
Proof.
  unfold admit. destruct (selected =? captured); [|reflexivity].
  destruct (walk read sf a src) as [[|[v|]] c];
    destruct (walk read df b dst) as [[|[u|]] d]; simpl; intuition discriminate.
Qed.

Theorem admissible_move_has_exact_source_and_vacancy selected captured read s t a b i sf df :
  partitioned s -> exact_tree read s -> partitioned t -> exact_tree read t ->
  fst (admit selected captured read (root s) (root t) a b i sf df) = true ->
  selected = captured /\ lookup a (flatten s) = Some i /\ lookup b (flatten t) = None.
Proof.
  intros PS ES PT ET. unfold admit. destruct (selected =? captured) eqn:V; [|discriminate].
  destruct (walk read sf a (root s)) as [[|[x|]] c] eqn:S;
    destruct (walk read df b (root t)) as [[|[y|]] d] eqn:T; try discriminate.
  simpl. intro I. apply Nat.eqb_eq in I. subst x. apply Nat.eqb_eq in V.
  split; [assumption|]. split; symmetry; eapply checked_matches_cold; eauto;
    first [now rewrite S | now rewrite T].
Qed.

Theorem two_paths_read_bound selected captured read s t a b i :
  snd (admit selected captured read (root s) (root t) a b i (height s) (height t))
    <= height s + height t.
Proof.
  unfold admit. destruct (selected =? captured); [|simpl; lia].
  pose proof (walk_read_bound read (height s) a (root s)) as S.
  pose proof (walk_read_bound read (height t) b (root t)) as T.
  destruct (walk read (height s) a (root s)), (walk read (height t) b (root t));
    simpl in *; lia.
Qed.

(* Only the selected route needs available bytes. Admission still verifies
   how that route partitions the cold directory; this does not make an
   unavailable sibling readable, nor does it complete a cold scrub. *)
Fixpoint available_path read name t : Prop := match t with
  | Tip _ _ => read (root t) = Some (body t)
  | Fork _ p l r => read (root t) = Some (body t) /\
      if name <? p then available_path read name l else available_path read name r
  end.

Theorem one_path_is_enough read name t fuel :
  partitioned t -> available_path read name t -> height t <= fuel ->
  fst (walk read fuel name (root t)) = Checked (lookup name (flatten t)).
Proof.
  revert fuel. induction t as [id rows|id pivot l IL r IR]; intros [|fuel] P A F;
    try (simpl in F; lia).
  - cbn [walk]. now rewrite A.
  - pose proof (fork_cold pivot l r name P) as Cold.
    destruct P as [_ [_ [PL PR]]]. destruct A as [R A].
    simpl in F, Cold. cbn [walk]. rewrite R. cbn [body].
    change (fst (let '(answer, reads) :=
      walk read fuel name (if name <? pivot then root l else root r) in
      (answer, S reads)) = Checked (lookup name (flatten l ++ flatten r))).
    rewrite Cold. destruct (name <? pivot).
    + assert (height l <= fuel) by lia. specialize (IL _ PL A H).
      now destruct (walk read fuel name (root l)).
    + assert (height r <= fuel) by lia. specialize (IR _ PR A H).
      now destruct (walk read fuel name (root r)).
Qed.

Theorem observed_move_has_same_cold_plan selected captured read s t p q a b i sf df :
  partitioned s -> exact_tree read s -> partitioned t -> exact_tree read t -> p <> q ->
  fst (admit selected captured read (root s) (root t) a b i sf df) = true ->
  plan p q a b i (flatten s) (flatten t) =
    Some (without a (flatten s), (b, i) :: flatten t).
Proof.
  intros PS ES PT ET Diff Admitted.
  destruct (admissible_move_has_exact_source_and_vacancy _ _ _ _ _ _ _ _ _ _ PS ES PT ET Admitted)
    as [_ [Source Destination]].
  apply Nat.eqb_neq in Diff. unfold plan. now rewrite Diff, Source, Destination, Nat.eqb_refl.
Qed.

(* Concrete split at 8: the equal key routes right. The left reference is
   deliberately unavailable, but not needed. A missing right reference
   must instead fail the exact same request. *)
Definition split_example ref := match ref with
  | 0 => Some (Split 8 1 2)
  | 2 => Some (Leaf [(9, 17)])
  | _ => None
  end.
Example vacancy_at_split : walk split_example 2 8 0 = (Checked None, 2).
Proof. reflexivity. Qed.
Example unavailable_branch_is_not_vacant : walk split_example 2 7 0 = (Fault, 2).
Proof. reflexivity. Qed.
Example exhausted_branch_is_not_vacant : walk split_example 1 8 0 = (Fault, 1).
Proof. reflexivity. Qed.

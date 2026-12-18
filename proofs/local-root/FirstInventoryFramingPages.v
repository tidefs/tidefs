From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List Lia.
Import ListNotations.

(* The caller authenticates each fetched page against the exact selected
   member, epoch and descriptor. A page may not substitute a cache entry.
   These laws assume that authentication and do not model encoding or I/O. *)
Inductive row := Put (key birth : nat) | Delete (key : nat) | Retire (key : nat).
Definition index := list (nat * nat).
Definition state := (index * list nat)%type.
Definition without (key : nat) (live : index) :=
  filter (fun entry => negb (Nat.eqb key (fst entry))) live.
Definition apply_row (s : state) (r : row) : state :=
  let '(live, retired) := s in
  match r with
  | Put key birth => ((key, birth) :: without key live, retired)
  | Delete key => (without key live, retired)
  | Retire key =>
      match find (fun entry => Nat.eqb key (fst entry)) live with
      | Some (_, birth) => (without key live, birth :: retired)
      | None => s
      end
  end.

Definition replay (s : state) (rows : list row) := fold_left apply_row rows s.
Definition replay_pages (s : state) (pages : list (list row)) :=
  fold_left replay pages s.

Theorem pages_apply_the_ordered_rows : forall pages s,
  replay_pages s pages = replay s (concat pages).
Proof.
  induction pages as [|p rest IH]; intro s; [reflexivity|].
  change (replay_pages (replay s p) rest = replay s (p ++ concat rest)).
  rewrite IH. unfold replay. now rewrite fold_left_app.
Qed.

Example retirement_uses_the_preceding_birth :
  replay_pages ([], []) [[Put 7 11]; [Retire 7; Put 7 23]] = ([(7, 23)], [11]).
Proof. reflexivity. Qed.

Record page := {
  page_ordinal : nat;
  page_rows : list row;
}.

Fixpoint exact_pages (ordinal left : nat) (pages : list page) : bool :=
  match pages with
  | [] => Nat.eqb left 0
  | p :: tail =>
      let n := length (page_rows p) in
      Nat.eqb (page_ordinal p) ordinal && (0 <? n) && (n <=? 291) &&
      (n <=? left) && exact_pages (ordinal + n) (left - n) tail
  end.

Theorem accepted_pages_account_for_the_entire_selected_count : forall pages first count,
  exact_pages first count pages = true ->
  length (concat (map page_rows pages)) = count.
Proof.
  induction pages as [|p rest IH]; intros first count H; simpl in *.
  - apply Nat.eqb_eq in H. lia.
  - repeat rewrite andb_true_iff in H.
    destruct H as [[[[Hordinal Hnonempty] Hpage] Hbound] Hrest].
    apply Nat.leb_le in Hbound.
    rewrite length_app, (IH _ _ Hrest). lia.
Qed.

Theorem a_gapped_or_repeated_page_cannot_supply_a_prefix : forall first count p rest,
  page_ordinal p <> first -> exact_pages first count (p :: rest) = false.
Proof.
  intros first count p rest H. apply Nat.eqb_neq in H. simpl. now rewrite H.
Qed.

Inductive observed := Exact | Incomplete | Diverged.
Inductive action := Stage | Retry | Fence.
Definition decide (page_authority active_tail receipt : observed) : action :=
  match page_authority, active_tail, receipt with
  | Diverged, _, _ | _, Diverged, _ | _, _, Diverged => Fence
  | Exact, Exact, Exact => Stage
  | _, _, _ => Retry
  end.

Theorem no_staging_with_missing_or_divergent_evidence : forall p t r,
  decide p t r = Stage -> p = Exact /\ t = Exact /\ r = Exact.
Proof. destruct p, t, r; cbn; intuition discriminate. Qed.

(* The first durable selector may expose the new inventory to cold open.
   It cannot release the old framing: a cut can still leave one old copy. *)
Inductive selectors := PriorPair | SplitPair | SuccessorPair.
Definition release_framing (p : selectors) : bool :=
  match p with SuccessorPair => true | _ => false end.
Theorem split_selection_never_releases_framing : release_framing SplitPair = false.
Proof. reflexivity. Qed.

Print Assumptions pages_apply_the_ordered_rows.
Print Assumptions accepted_pages_account_for_the_entire_selected_count.
Print Assumptions a_gapped_or_repeated_page_cannot_supply_a_prefix.
Print Assumptions no_staging_with_missing_or_divergent_evidence.
Print Assumptions split_selection_never_releases_framing.

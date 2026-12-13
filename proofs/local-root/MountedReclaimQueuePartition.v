From Stdlib Require Import Bool Lia Lists.List Logic.Classical_Prop.
Import ListNotations.

(* The selector is the exact receipt-selected canonical root. Unselected
   durable page records cannot make additions visible; a selected index
   without all its exact pages refuses. The model assumes those read and
   selector contracts; it does not prove a Rust or raw media implementation. *)
Section Publish.
Variable Entry : Type.
Variable old next : list Entry.
Variable completed : Entry -> Prop.
Hypothesis removal_implies_completion : forall e,
  In e old -> ~ In e next -> completed e.

Definition recover (selected all_pages_exact : bool) : option (list Entry) :=
  if selected then if all_pages_exact then Some next else None else Some old.

Theorem unselected_pages_cannot_change_recovery : forall exact,
  recover false exact = Some old.
Proof. reflexivity. Qed.

Theorem selected_missing_dependency_refuses : recover true false = None.
Proof. reflexivity. Qed.

Theorem recovered_queue_keeps_unfinished_predecessor : forall s exact entries e,
  recover s exact = Some entries -> In e old -> ~ completed e -> In e entries.
Proof.
  intros [] [] entries e H Hold Hunfinished; inversion H; subst; auto;
    destruct (classic (In e next)) as [Hin|Hout]; auto;
    exfalso; apply Hunfinished; now apply removal_implies_completion.
Qed.

Theorem acknowledged_publication_has_exact_entries : recover true true = Some next.
Proof. reflexivity. Qed.
End Publish.

(* Fixed selected queue and receipt identities. In this model, a page may
   fail independently after the last check; only a fresh observation can
   tell the two media states apart. A read may observe several pages. *)
Section Freshness.
  Variable decide : list bool -> bool.

  Definition observe (pages : list nat) (exact : nat -> bool) :=
    map exact pages.

  Lemma unread_damage_same_observations pages damaged :
    ~ In damaged pages ->
    observe pages (fun _ => true) =
    observe pages (fun p => negb (Nat.eqb p damaged)).
  Proof.
    induction pages as [|p rest IH]; simpl; [reflexivity|].
    intro Missing. f_equal.
    - destruct (Nat.eqb p damaged) eqn:E; [|reflexivity].
      apply PeanoNat.Nat.eqb_eq in E. subst. exfalso. apply Missing. now left.
    - apply IH. intro Present. apply Missing. now right.
  Qed.

  Theorem fresh_damage_refusal_requires_observing_each_selected_page selected observed :
    decide (observe observed (fun _ => true)) = true ->
    (forall p, In p selected ->
      decide (observe observed (fun q => negb (Nat.eqb q p))) = false) ->
    incl selected observed.
  Proof.
    intros Healthy Refuses p Selected.
    destruct (in_dec PeanoNat.Nat.eq_dec p observed) as [Present|Missing]; [exact Present|].
    rewrite (unread_damage_same_observations observed p Missing) in Healthy.
    rewrite (Refuses p Selected) in Healthy. discriminate.
  Qed.
End Freshness.

Print Assumptions fresh_damage_refusal_requires_observing_each_selected_page.

(* Charge the index first. No page may issue before the entire wave fits. *)
Section ReadAdmission.
  Variable index_reads index_bytes : nat.

  Definition fits_pages reads bytes page_reads page_bytes :=
    PeanoNat.Nat.leb (index_reads + page_reads) reads &&
    PeanoNat.Nat.leb (index_bytes + page_bytes) bytes.

  Theorem admitted_page_wave_fits_both_dimensions reads bytes page_reads page_bytes :
    fits_pages reads bytes page_reads page_bytes = true ->
    page_reads <= reads - index_reads /\ page_bytes <= bytes - index_bytes.
  Proof.
    unfold fits_pages. rewrite Bool.andb_true_iff, !PeanoNat.Nat.leb_le.
    lia.
  Qed.
End ReadAdmission.

Print Assumptions admitted_page_wave_fits_both_dimensions.

(* The owner owns the attempt and live-state checks. A stale completion is
   discarded before interpreting the worker's result, even if it failed. *)
Inductive WorkerCheck := Verified | Changed | Failed.
Definition collect_pages same_attempt same_root same_births (check : WorkerCheck)
    : option bool :=
  if same_attempt && same_root && same_births then
    match check with Verified => Some true | Changed => None | Failed => Some false end
  else None.

Theorem foreign_page_result_is_ignored r b w : collect_pages false r b w = None.
Proof. reflexivity. Qed.

Theorem stale_page_failure_is_ignored r b :
  r = false \/ b = false -> collect_pages true r b Failed = None.
Proof. intros [E | E]; subst; destruct r || destruct b; reflexivity. Qed.

Theorem only_exact_verified_pages_admit a r b w :
  collect_pages a r b w = Some true ->
  a = true /\ r = true /\ b = true /\ w = Verified.
Proof. destruct a, r, b, w; simpl; intros E; try discriminate; auto. Qed.

Print Assumptions only_exact_verified_pages_admit.

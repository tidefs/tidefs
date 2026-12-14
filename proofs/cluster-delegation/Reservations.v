(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Holder.
Import ListNotations.

(* One dataset, applied committed commands only. An owner names one cache-domain
   incarnation, not a TCP connection. Returning takes authenticated evidence;
   a timeout has no transition. Never remove a reservation when sending recall. *)
Record row := Row { owner : nat; issued : grant; closing : bool }.
Record book := Book { last : nat; rows : list row }.
Definition empty := Book 0 [].
Definition pair_ok a b := negb (owner a =? owner b) &&
  match right (issued a), right (issued b) with Read, Read => true | _, _ => false end.
Definition acquire b who m :=
  let t := Grant (S (last b)) m in let r := Row who t false in
  if forallb (pair_ok r) (rows b) then Some (Book (serial t) (r :: rows b), t) else None.
Definition exact who g r := (owner r =? who) && (serial (issued r) =? g).
Definition mark who g r := if exact who g r then Row (owner r) (issued r) true else r.
Definition start_recall b who g := Book (last b) (map (mark who g) (rows b)).
Definition returned b who g := Book (last b) (filter (fun r => negb (exact who g r && closing r)) (rows b)).

Inductive safe : list row -> Prop :=
| SafeEmpty : safe []
| SafeCons a xs : Forall (fun b => pair_ok a b = true) xs -> safe xs -> safe (a :: xs).

(* One fixed-size payload allowance per reservation. A full tier does not
   change the base decision to issue a read grant. *)
Definition cache_count (rs : list (row * bool)) := length (filter snd rs).
Definition cache_issue cap requested rs r :=
  (r, requested && (cache_count rs <? cap)) :: rs.
Definition cache_recall who g (rs : list (row * bool)) :=
  map (fun '(r, charged) => (mark who g r, charged)) rs.
Definition cache_release who g (rs : list (row * bool)) :=
  filter (fun '(r, _) => negb (exact who g r && closing r)) rs.

Theorem full_cache_still_issues_reader cap requested rs r : cache_count rs >= cap ->
  cache_issue cap requested rs r = (r, false) :: rs.
Proof. intro H. apply Nat.ltb_ge in H. unfold cache_issue. rewrite H, andb_false_r. reflexivity. Qed.

Theorem cache_recall_keeps_charge who g rs : cache_count (cache_recall who g rs) = cache_count rs.
Proof. unfold cache_count, cache_recall. induction rs as [|[r [|]] rs IH]; simpl; now rewrite ?IH. Qed.

Lemma cache_release_nonincreasing who g rs : cache_count (cache_release who g rs) <= cache_count rs.
Proof.
  unfold cache_count, cache_release. induction rs as [|[r [|]] rs IH]; simpl; auto;
    destruct (negb (exact who g r && closing r)); simpl; lia.
Qed.

Inductive cache_event := Charge (requested : bool) (r : row) | Calling (who g : nat)
  | Released (who g : nat) | NewTerm.
Definition cache_step cap rs e := match e with
  | Charge requested r => cache_issue cap requested rs r
  | Calling who g => cache_recall who g rs
  | Released who g => cache_release who g rs
  | NewTerm => rs
end.

Theorem cache_history_bounded cap es : cache_count (fold_left (cache_step cap) es []) <= cap.
Proof.
  assert (forall rs, cache_count rs <= cap -> cache_count (fold_left (cache_step cap) es rs) <= cap).
  { induction es as [|e es IH]; cbn [fold_left]; auto.
    intros rs H; apply IH. destruct e; simpl.
    - unfold cache_issue. destruct (cache_count rs <? cap) eqn:B;
        [rewrite andb_true_r; apply Nat.ltb_lt in B; destruct requested|rewrite andb_false_r];
        unfold cache_count in *; simpl; lia.
    - now rewrite cache_recall_keeps_charge.
    - eapply Nat.le_trans; eauto using cache_release_nonincreasing.
    - exact H. }
  apply H. apply Nat.le_0_l.
Qed.
(* Both projections describe one row, with the same exact release. Process
   and voter loss can erase local state but never remove this committed row. *)
Definition tier_row := (row * (bool * bool))%type.
Definition tier_project (disk : bool) (rs : list tier_row) :=
  map (fun '(r, (ram, flash)) => (r, if disk then flash else ram)) rs.
Inductive tier_event := TierIssue (ram disk : bool) (r : row)
  | TierRecall (who g : nat) | TierReturn (who g : nat) | TierLoss.
Definition tier_project_event (disk : bool) e := match e with
  | TierIssue ram flash r => Charge (if disk then flash else ram) r
  | TierRecall who g => Calling who g
  | TierReturn who g => Released who g
  | TierLoss => NewTerm
end.
Definition tier_step ram_cap disk_cap (rs : list tier_row) e := match e with
  | TierIssue ram flash r => (r,
      (ram && (cache_count (tier_project false rs) <? ram_cap),
       flash && (cache_count (tier_project true rs) <? disk_cap))) :: rs
  | TierRecall who g => map (fun '(r, tiers) => (mark who g r, tiers)) rs
  | TierReturn who g => filter (fun '(r, _) => negb (exact who g r && closing r)) rs
  | TierLoss => rs
end.
(* Losing optional cache media changes neither tier's ordered claim. *)
Theorem tier_media_loss_keeps_charge ram disk rs :
  tier_step ram disk rs TierLoss = rs.
Proof. reflexivity. Qed.

(* The NVMe route requires the controller's local transport and PCI
   backing in addition to the NVMe driver on the backing device. *)
Definition flash_backing virtio pcie pci nvme := virtio || (pcie && pci && nvme).
Theorem non_virtio_flash_requires_pcie_controller virtio pcie pci nvme :
  virtio = false -> flash_backing virtio pcie pci nvme = true ->
  pcie = true /\ pci = true /\ nvme = true.
Proof. intros ->. simpl. repeat rewrite andb_true_iff. tauto. Qed.

Lemma tier_step_projects ram disk rs e tier :
  tier_project tier (tier_step ram disk rs e) =
  cache_step (if tier then disk else ram) (tier_project tier rs) (tier_project_event tier e).
Proof.
  destruct e; simpl; try (destruct tier; reflexivity).
  - induction rs as [|[r [a b]] rs IH]; simpl; now rewrite ?IH.
  - induction rs as [|[r [a b]] rs IH]; simpl; [reflexivity|].
    destruct (negb (exact who g r && closing r)); simpl; now rewrite IH.
Qed.
Theorem tier_history_bounded ram disk es :
  let rs := fold_left (tier_step ram disk) es [] in
  cache_count (tier_project false rs) <= ram /\ cache_count (tier_project true rs) <= disk.
Proof.
  assert (forall es rs tier,
    tier_project tier (fold_left (tier_step ram disk) es rs) =
    fold_left (cache_step (if tier then disk else ram)) (map (tier_project_event tier) es)
      (tier_project tier rs)) as H.
  { intro events; induction events as [|e events IH]; simpl; intros; [reflexivity|now rewrite IH, tier_step_projects]. }
  cbn zeta. split; rewrite H; apply cache_history_bounded.
Qed.

Lemma safe_filter xs f : safe xs -> safe (filter f xs).
Proof. intros H. induction H; simpl; [constructor|]. destruct (f a); auto.
 constructor; auto. apply Forall_forall. intros x I; apply filter_In in I as [I _]. now apply (proj1 (Forall_forall _ _) H). Qed.
Lemma mark_pair who g a b : pair_ok (mark who g a) (mark who g b) = pair_ok a b.
Proof. unfold mark; destruct (exact who g a), (exact who g b); reflexivity. Qed.
Lemma safe_recall xs who g : safe xs -> safe (map (mark who g) xs).
Proof. intros H; induction H; simpl; constructor; auto. apply Forall_forall.
 intros x I; apply in_map_iff in I as (r & <- & I). rewrite mark_pair. now apply (proj1 (Forall_forall _ _) H). Qed.
Inductive command := Acquire (who:nat) (m:mode) | StartRecall (who g:nat) | Returned (who g:nat).
Definition apply_command b c := match c with
 | Acquire who m => match acquire b who m with Some (b',_) => b' | None => b end
 | StartRecall who g => start_recall b who g | Returned who g => returned b who g end.
Lemma safe_step b c : safe (rows b) -> safe (rows (apply_command b c)).
Proof. intros H. destruct c; simpl.
 - unfold acquire; destruct (forallb _ _) eqn:B; auto. constructor; auto.
   apply Forall_forall. exact (proj1 (forallb_forall _ _) B).
 - apply safe_recall, H.
 - apply safe_filter, H.
Qed.
Theorem safe_history cs : safe (rows (fold_left apply_command cs empty)).
Proof. assert (forall b, safe (rows b) -> safe (rows (fold_left apply_command cs b))) as H.
 { induction cs; simpl; auto using safe_step. } apply H; constructor. Qed.
Lemma writer_alone xs r : safe xs -> In r xs -> right (issued r) = Write -> xs = [r].
Proof. intros H; induction H; [simpl; tauto|]. intros [<-|I] W.
 - destruct xs as [|s xs]; auto. inversion H as [|? ? B]; subst. unfold pair_ok in B.
   rewrite W, andb_false_r in B; discriminate.
 - pose proof (proj1 (Forall_forall _ _) H r I) as B. unfold pair_ok in B.
   rewrite W in B. destruct (right (issued a)); rewrite andb_false_r in B; discriminate.
Qed.
Theorem no_competing_writer cs r : let xs := rows (fold_left apply_command cs empty) in
  In r xs -> right (issued r) = Write -> xs = [r].
Proof. intros xs. apply writer_alone, safe_history. Qed.
Theorem release_exact b who g r : In r (rows b) ->
  (~ In r (rows (returned b who g)) <-> owner r = who /\ serial (issued r) = g /\ closing r = true).
Proof. intros I. simpl. rewrite filter_In, negb_true_iff. unfold exact.
 destruct (Nat.eqb_spec (owner r) who), (Nat.eqb_spec (serial (issued r)) g), (closing r);
 simpl; intuition congruence. Qed.

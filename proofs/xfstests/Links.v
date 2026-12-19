(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia.
Import ListNotations.

(* Names in a private, initially empty directory. Hard links
   share an inode, not a second copy of its attributes. A held descriptor
   identifies an inode independently of which (if any) names remain. *)
Definition dir := list (nat * nat).
Fixpoint lookup (k : nat) (d : dir) : option nat :=
  match d with
  | [] => None
  | (key, ino) :: tl => if Nat.eqb k key then Some ino else lookup k tl
  end.
Fixpoint erase (k : nat) (d : dir) : dir :=
  match d with
  | [] => []
  | (key, ino) :: tl => if Nat.eqb k key then tl else (key, ino) :: erase k tl
  end.
Definition links (i : nat) (d : dir) := count_occ Nat.eq_dec (map snd d) i.
Definition valid (d : dir) := NoDup (map fst d).

Lemma lookup_missing k d : lookup k d = None <-> ~ In k (map fst d).
Proof.
  induction d as [|[key i] tl IH]; simpl; [tauto|].
  destruct (Nat.eqb_spec k key); subst; intuition congruence.
Qed.
Lemma erase_names k d : incl (map fst (erase k d)) (map fst d).
Proof.
  unfold incl. induction d as [|[key i] tl IH]; simpl; [tauto|].
  destruct (k =? key); simpl; firstorder.
Qed.
Lemma erase_valid k d : valid d -> valid (erase k d).
Proof.
  induction d as [|[key i] tl IH]; simpl; [auto|].
  intro V. inversion V as [|? ? Fresh Rest]; subst. destruct (k =? key); [exact Rest|].
  constructor; [intro InKey; apply Fresh; eapply erase_names; exact InKey|apply IH; exact Rest].
Qed.
Lemma erase_count k d found q : lookup k d = Some found ->
  links q d = (if Nat.eq_dec found q then 1 else 0) + links q (erase k d).
Proof.
  induction d as [|[key i] tl IH]; simpl; [discriminate|].
  destruct (k =? key); intro E.
  - injection E as <-. unfold links; simpl. destruct (Nat.eq_dec i q); lia.
  - specialize (IH E). unfold links in *; simpl. destruct (Nat.eq_dec i q), (Nat.eq_dec found q); lia.
Qed.

Inductive edit := Link (src dst : nat) | Unlink (key : nat).
Inductive reply := OK | Missing | Exists.
Definition step (d : dir) (e : edit) : reply * dir :=
  match e with
  | Link src dst => match lookup src d, lookup dst d with
    | None, _ => (Missing,d) | Some _, Some _ => (Exists,d)
    | Some i, None => (OK,(dst,i)::d) end
  | Unlink key => match lookup key d with
    | None => (Missing,d) | Some _ => (OK,erase key d) end
  end.
Theorem step_preserves_names d e : valid d -> valid (snd (step d e)).
Proof.
  intro V. destruct e as [s t|k]; cbn [step].
  - destruct (lookup s d), (lookup t d) eqn:T; simpl; auto.
    constructor; [apply lookup_missing; exact T|exact V].
  - destruct (lookup k d); simpl; auto using erase_valid.
Qed.
Theorem refused_is_unchanged d e : fst (step d e) <> OK -> snd (step d e) = d.
Proof.
  destruct e as [s t|k]; cbn [step]; [destruct (lookup s d), (lookup t d)|destruct (lookup k d)]; simpl; congruence.
Qed.
Theorem link_count_step d s t after q : step d (Link s t) = (OK, after) ->
  exists i, lookup s d = Some i /\ lookup t d = None /\
    links q after = (if Nat.eq_dec i q then 1 else 0) + links q d.
Proof.
  unfold step. destruct (lookup s d) as [i|], (lookup t d); try discriminate.
  intros [= <-]. exists i. repeat split. unfold links; simpl. destruct (Nat.eq_dec i q); lia.
Qed.
Theorem unlink_count_step d k after q : step d (Unlink k) = (OK, after) ->
  exists i, lookup k d = Some i /\
    links q d = (if Nat.eq_dec i q then 1 else 0) + links q after.
Proof.
  unfold step. destruct (lookup k d) as [i|] eqn:E; [|discriminate].
  intros [= <-]. exists i. split; [reflexivity|eapply erase_count; exact E].
Qed.

(* Observe both paths and already-open descriptors. A name lookup cannot
   report a zero-link file; an open descriptor can, even after name reuse. *)
Definition by_name d k := option_map (fun i => (i, links i d)) (lookup k d).
Lemma lookup_positive d k i : lookup k d = Some i -> 0 < links i d.
Proof.
  induction d as [|[key j] tl IH]; cbn [lookup]; [discriminate|].
  destruct (k =? key); intro E; unfold links in *; simpl.
  - injection E as ->. destruct (Nat.eq_dec i i); lia.
  - specialize (IH E). destruct (Nat.eq_dec j i); lia.
Qed.

Lemma lookup_erase d k q : valid d -> lookup q (erase k d) =
  if Nat.eqb k q then None else lookup q d.
Proof.
  induction d as [|[key i] tl IH]; cbn [erase lookup].
  - destruct (k =? q); reflexivity.
  - intro V. inversion V as [|? ? Fresh Rest]; subst.
    destruct (Nat.eqb_spec k key) as [->|Ne]; cbn [lookup].
    + destruct (Nat.eqb_spec key q) as [->|Nq].
      * apply lookup_missing. exact Fresh.
      * destruct (Nat.eqb_spec q key); congruence.
    + destruct (Nat.eqb_spec q key) as [->|Nq].
      * destruct (Nat.eqb_spec k key); congruence.
      * now apply IH.
Qed.
Theorem link_names d src dst after q : step d (Link src dst) = (OK,after) ->
  lookup q after = if q =? dst then lookup src d else lookup q d.
Proof.
  cbn [step]. destruct (lookup src d), (lookup dst d); try discriminate.
  intros [= <-]. reflexivity.
Qed.
Theorem unlink_names d key after q : valid d -> step d (Unlink key) = (OK,after) ->
  lookup q after = if key =? q then None else lookup q d.
Proof.
  intros V. cbn [step]. destruct (lookup key d); [|discriminate].
  intros [= <-]. now apply lookup_erase.
Qed.

(* An alias of a symlink observes its inode's target bytes, not the
   inode at the destination of the symlink. Both name edits leave the
   inode-indexed target unchanged when at least one name survives. *)
Definition symlink_target (targets : nat -> option (list nat)) d k :=
  match lookup k d with Some i => targets i | None => None end.

Theorem symlink_alias_survives_source_unlink targets d src dst linked after :
  src <> dst ->
  step d (Link src dst) = (OK, linked) -> valid linked ->
  step linked (Unlink src) = (OK, after) ->
  lookup dst after = lookup src d /\
  symlink_target targets after dst = symlink_target targets d src.
Proof.
  intros Dist LinkStep Valid UnlinkStep.
  assert (Alias : lookup dst after = lookup src d).
  { rewrite (unlink_names linked src after dst Valid UnlinkStep).
    apply Nat.eqb_neq in Dist. rewrite Dist.
    rewrite (link_names d src dst linked dst LinkStep), Nat.eqb_refl. reflexivity. }
  split; [exact Alias|unfold symlink_target; now rewrite Alias].
Qed.
Print Assumptions symlink_alias_survives_source_unlink.

Inductive LocalLinkKind := Regular | Symlink | Fifo | Socket | Directory | Device | Whiteout.
Definition local_link_allowed kind :=
  match kind with
  | Regular | Symlink | Fifo | Socket => true
  | Directory | Device | Whiteout => false
  end.

Theorem local_link_admission kind :
  local_link_allowed kind = true <->
    kind = Regular \/ kind = Symlink \/ kind = Fifo \/ kind = Socket.
Proof. destruct kind; cbn; intuition discriminate. Qed.

(* The namespace entry carries the existing inode, never a new endpoint. *)
Theorem local_link_alias_keeps_inode_kind (kinds : nat -> LocalLinkKind) d src dst after i :
  lookup src d = Some i -> local_link_allowed (kinds i) = true ->
  step d (Link src dst) = (OK, after) ->
  lookup dst after = Some i /\ option_map kinds (lookup dst after) = Some (kinds i).
Proof.
  intros Source _ LinkStep.
  rewrite (link_names d src dst after dst LinkStep), Nat.eqb_refl, Source.
  auto.
Qed.
Print Assumptions local_link_admission.
Print Assumptions local_link_alias_keeps_inode_kind.

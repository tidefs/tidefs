(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia Bool.
Import ListNotations.

(* One configured pathname. Different chains have disjoint names, even if
   their basenames or bytes coincide. Contents are opaque immutable values. *)
Inductive name := Head | Slot (index : nat) | Last.
Definition name_eq : forall a b : name, {a=b}+{a<>b}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Inductive op := Copy (src dst : name) | Move (src dst : name) | Remove (src : name).
Definition extend n := Copy (match n with 0 => Head | S i => Slot i end) (Slot n).
Definition finish n := match n with 0 => [] | S i =>
  Move (Slot i) Last :: map (fun k => Remove (Slot k)) (seq 0 i) end.

Section Images.
Context {A : Type}.
Definition view := name -> option A.
Definition put (d : view) k v : view := fun p => if name_eq p k then v else d p.
Definition step (d : view) o : option view := match o with
  | Copy s t => match d s, d t with Some a,None => Some (put d t (Some a)) | _,_ => None end
  | Move s t => match d s with None => None | Some a => Some (put (put d s None) t (Some a)) end
  | Remove s => match d s with None => None | Some _ => Some (put d s None) end end.
Fixpoint run (d : view) ops := match ops with [] => Some d | o::rest =>
  match step d o with Some d' => run d' rest | None => None end end.
Definition image (head : A) last n p := match p with Head => Some head | Last => last
  | Slot i => if i <? n then Some head else None end.
Definition matches (d : view) head last n := forall p, d p = image head last n p.

Theorem extend_exact d h l n : matches d h l n -> exists d',
  step d (extend n) = Some d' /\ matches d' h l (S n).
Proof.
  intro H. unfold step, extend. rewrite !H. cbn [image]. rewrite Nat.ltb_irrefl.
  assert (E: image h l n (match n with 0 => Head | S j => Slot j end) = Some h).
  { destruct n; cbn [image]; auto. now rewrite (proj2 (Nat.ltb_lt _ _) (Nat.lt_succ_diag_r n)). }
  rewrite E. eexists; split; [reflexivity|]. intros [|i|]; unfold put; destruct name_eq;
    try discriminate; rewrite ?H; cbn [image]; auto.
  - injection e as ->. now rewrite (proj2 (Nat.ltb_lt _ _) (Nat.lt_succ_diag_r n)).
  - destruct (Nat.ltb_spec i n), (Nat.ltb_spec i (S n)); auto; exfalso; apply n0; f_equal; lia.
Qed.

(* During ascending cleanup only [start,start+count) is still present. *)
Lemma clear_range d start count h l :
  (forall p, d p = match p with Head => Some h | Last => l | Slot k =>
    if (start <=? k) && (k <? start + count) then Some h else None end) ->
  exists d', run d (map (fun k => Remove (Slot k)) (seq start count)) = Some d' /\ matches d' h l 0.
Proof.
  revert start d. induction count as [|n IH]; intros start d D.
  - exists d; split; [reflexivity|]. intros [|k|]; rewrite D; cbn [image]; auto.
    destruct (Nat.leb_spec start k), (Nat.ltb_spec k (start+0)); simpl; auto; lia.
  - cbn [seq map run step]. rewrite D, Nat.leb_refl.
    rewrite (proj2 (Nat.ltb_lt start (start+S n)) ltac:(lia)). cbn. apply IH.
    intros [|k|]; unfold put; destruct name_eq; try discriminate; rewrite ?D; auto.
    + injection e as ->. now rewrite (proj2 (Nat.leb_gt (S start) start) ltac:(lia)).
    + destruct (Nat.leb_spec start k), (Nat.ltb_spec k (start+S n)),
        (Nat.leb_spec (S start) k), (Nat.ltb_spec k (S start+n)); cbn; auto;
        exfalso; apply n0; f_equal; lia.
Qed.
Definition next_tail (h : A) prev n := match n with 0 => prev | S _ => Some h end.
Theorem finish_exact d h l n : matches d h l n -> exists d',
  run d (finish n) = Some d' /\ matches d' h (next_tail h l n) 0.
Proof.
  intro D. destruct n as [|n]; [exists d; auto|]. cbn [finish run step]. rewrite D; cbn [image].
  rewrite (proj2 (Nat.ltb_lt _ _) (Nat.lt_succ_diag_r n)). apply clear_range.
  intros [|k|]; unfold put; repeat destruct name_eq; try discriminate; rewrite ?D; cbn [image]; auto.
  - injection e as ->. now rewrite Nat.ltb_irrefl.
  - cbn [Nat.leb Nat.add andb]. destruct (Nat.ltb_spec k n), (Nat.ltb_spec k (S n)); auto; exfalso; apply n1; f_equal; lia.
  - congruence.

Qed.
(* Composition over an arbitrary successful chain, including n=0: a stale
   previous .last is retained exactly when there were no copies this round. *)
Lemma run_append d xs mid ys final : run d xs = Some mid -> run mid ys = Some final ->
  run d (xs ++ ys) = Some final.
Proof.
  revert d. induction xs as [|x xs IH]; cbn; intros d E F.
  - now injection E as ->.
  - destruct (step d x); [eauto|discriminate].
Qed.
Fixpoint grow from count := match count with 0 => [] | S n => extend from :: grow (S from) n end.
Lemma grow_exact d h l from count : matches d h l from -> exists d',
  run d (grow from count) = Some d' /\ matches d' h l (from+count).
Proof.
  revert from d. induction count as [|n IH]; intros k d H.
  - rewrite Nat.add_0_r. exists d; auto.
  - destruct (extend_exact _ _ _ _ H) as [next [E Hn]]. cbn [grow run]. rewrite E.
    replace (k + S n) with (S k + n) by lia. now apply IH.
Qed.
Theorem round_exact d h prev n : matches d h prev 0 -> exists final,
  run d (grow 0 n ++ finish n) = Some final /\
  matches final h (next_tail h prev n) 0.
Proof.
  intro Init. destruct (grow_exact d h prev 0 n Init) as [mid [Build M]].
  destruct (finish_exact mid h prev n M) as [final [Seal F]]. exists final.
  split; [eapply run_append; eassumption|exact F].
Qed.
End Images.

Section Interleaving.
Context {A : Type}.
Definition store := nat -> @view A.
Definition at_key (s : store) k (v : @view A) : store :=
  fun q => if Nat.eqb q k then v else s q.
Fixpoint interleave (s : store) (ops : list (nat * op)) : option store := match ops with
  | [] => Some s | (k,o)::tl => match step (s k) o with
    | Some v => interleave (at_key s k v) tl | None => None end end.
Fixpoint project q (ops : list (nat * op)) := match ops with [] => []
  | (k,o)::tl => if q =? k then o::project q tl else project q tl end.
Theorem interleaving_projection s ops final q : interleave s ops = Some final ->
  run (s q) (project q ops) = Some (final q).
Proof.
  revert s. induction ops as [|[k o] tl IH]; cbn; intros s E; [now injection E as ->|].
  destruct (step (s k) o) as [v|] eqn:Step; [|discriminate]. specialize (IH _ E).
  unfold at_key in IH at 1. destruct (Nat.eqb_spec q k) as [->|Ne]; [cbn [run]; rewrite Step|]; exact IH.
Qed.
End Interleaving.

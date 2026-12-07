(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import Links.
Import ListNotations.

(* Stable equality tokens for observed inode numbers on one mount. Unlike the
   hard-link row this workload never introduces a second name for a live inode. *)
Inductive absent_op := StatMiss | UnlinkMiss.
Inductive event := New (key inode : nat) | ExistsAlready (key : nat)
  | Found (key inode : nat) | MissingName (op : absent_op) (key : nat) | Removed (key : nat) | Unexpected.
Inductive allowed : dir -> event -> dir -> Prop :=
  | CreateOK d k i : lookup k d = None -> ~ In i (map snd d) -> allowed d (New k i) ((k,i)::d)
  | ExclusiveRefused d k i : lookup k d = Some i -> allowed d (ExistsAlready k) d
  | LookupOK d k i : lookup k d = Some i -> allowed d (Found k i) d
  | NoEntry d op k : lookup k d = None -> allowed d (MissingName op k) d
  | UnlinkOK d k i : lookup k d = Some i -> allowed d (Removed k) (erase k d).
Definition advance d e := match e with
  | New k i => match lookup k d with None => if in_dec Nat.eq_dec i (map snd d)
      then None else Some ((k,i)::d) | Some _ => None end
  | ExistsAlready k => match lookup k d with Some _ => Some d | _ => None end
  | Found k i => match lookup k d with Some j => if i =? j then Some d else None | _ => None end
  | MissingName _ k => match lookup k d with None => Some d | _ => None end
  | Removed k => match lookup k d with Some _ => Some (erase k d) | _ => None end
  | Unexpected => None end.
Theorem advance_exact d e d' : advance d e = Some d' <-> allowed d e d'.
Proof.
  split.
  - destruct e; cbn [advance]; try discriminate; destruct (lookup key d) eqn:L; try discriminate.
    + destruct in_dec; [discriminate|intros [= <-]; now constructor].
    + intros [= <-]. eapply ExclusiveRefused; exact L.
    + destruct (Nat.eqb_spec inode n) as [->|]; [intros [= <-]; now constructor|discriminate].
    + intros [= <-]. now constructor.
    + intros [= <-]. eapply UnlinkOK; exact L.
  - intros A. destruct A; cbn [advance]; rewrite H; try reflexivity.
    + destruct in_dec; congruence.
    + now rewrite Nat.eqb_refl.
Qed.
Lemma erase_keeps_unique_inodes d k : NoDup (map snd d) -> NoDup (map snd (erase k d)).
Proof.
  induction d as [|[key i] tl IH]; cbn; [auto|]. inversion 1; subst.
  destruct (k =? key); cbn; auto. constructor; [|auto]. intro E. apply H2.
  clear - E. induction tl as [|[j x] tl IH]; cbn in *; [auto|].
  destruct (k =? j); cbn in *; intuition.
Qed.
Theorem allowed_keeps_unique d e next : allowed d e next ->
  valid d /\ NoDup (map snd d) -> valid next /\ NoDup (map snd next).
Proof.
  intros A [K I]. inversion A; subst; auto.
  - split; constructor; auto. now apply lookup_missing.
  - split; auto using erase_valid, erase_keeps_unique_inodes.
Qed.

Inductive history : dir -> list event -> dir -> Prop :=
  | Hnil d : history d [] d
  | Hcons d e mid rest final : allowed d e mid -> history mid rest final -> history d (e::rest) final.
Fixpoint replay d events := match events with [] => Some d | e::rest =>
  match advance d e with Some mid => replay mid rest | None => None end end.
Theorem replay_exact d events final : replay d events = Some final <-> history d events final.
Proof.
  revert d. induction events as [|e es IH]; intros d; cbn.
  - split; [intros [= ->]; constructor|inversion 1; reflexivity].
  - split.
    + destruct (advance d e) as [mid|] eqn:E; [|discriminate]. intros Rest.
      apply Hcons with (mid:=mid); [exact (proj1 (advance_exact _ _ _) E)|now apply IH].
    + inversion 1; subst. match goal with A : allowed _ _ _ |- _ => apply advance_exact in A; rewrite A end.
      now apply IH.
Qed.

(* Count exactly the six outcomes printed before cleanup. The same ENOENT
   transition can represent different operations in the upstream summary. *)
Inductive outcome := C | E | U | M | L | N.
Definition class ev := match ev with
  | New _ _ => Some C | ExistsAlready _ => Some E | Removed _ => Some U
  | MissingName UnlinkMiss _ => Some M | Found _ _ => Some L
  | MissingName StatMiss _ => Some N | Unexpected => None end.
Definition eqout : forall x y : outcome, {x=y}+{x<>y}.
Proof. decide equality. Defined.
Record counts := Counts { c:nat; e:nat; u:nat; m:nat; l:nat; n:nat }.
Definition zero := Counts 0 0 0 0 0 0.
Definition bump s ev := let '(Counts a b d f g h) := s in match class ev with
  | Some C => Counts (S a) b d f g h | Some E => Counts a (S b) d f g h
  | Some U => Counts a b (S d) f g h | Some M => Counts a b d (S f) g h
  | Some L => Counts a b d f (S g) h | Some N => Counts a b d f g (S h)
  | None => s end.
Definition bucket k s := match k with C=>c s | E=>e s | U=>u s | M=>m s | L=>l s | N=>n s end.
Definition matches k ev := match class ev with Some x => if eqout k x then true else false | None => false end.
Theorem tally_exact events k s : bucket k (fold_left bump events s) =
  bucket k s + length (filter (matches k) events).
Proof.
  revert s; induction events as [|ev tl IH]; intros s; cbn [fold_left filter length]; [now rewrite Nat.add_0_r|].
  rewrite IH. unfold matches, bump. destruct s, (class ev) as [[]|], k;
    cbn [eqout bucket c e u m l n length]; auto using Nat.add_succ_r, eq_sym.
Qed.

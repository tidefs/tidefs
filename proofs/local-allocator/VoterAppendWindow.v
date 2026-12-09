(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

(* One unit is an aligned frame. A seal binds the member's geometry and its
   verified enrollment. [None] denotes torn or unreadable; a contradictory
   well-formed record is rejected by the wire layer, not fed into this model.
   A cut can affect the record being written, not the untouched copy. *)
Definition seal := option nat.
Definition copies := (seal * seal)%type.
Definition highest (c : copies) : option nat :=
  match c with
  | (Some a, Some b) => Some (Nat.max a b)
  | (Some a, None) | (None, Some a) => Some a
  | _ => None
  end.
Definition keep_first (c : copies) :=
  match c with
  | (Some a, Some b) => b <=? a
  | (Some _, None) => true
  | _ => false
  end.
Definition update_weak (c : copies) (w : seal) : copies :=
  if keep_first c then (fst c, w) else (w, snd c).
Definition update_other (c : copies) (w : seal) (confirmed : nat) : copies :=
  if keep_first c then (w, Some confirmed) else (Some confirmed, w).

Lemma weak_keeps_known_limit c top w :
  highest c = Some top ->
  exists n, highest (update_weak c w) = Some n /\ top <= n.
Proof.
  destruct c as [[a|] [b|]], w as [w|]; simpl; intros E; try discriminate;
    injection E as <-; unfold update_weak, keep_first; simpl; try (eexists; split; [reflexivity|lia]).
  all: destruct (b <=? a) eqn:B; simpl;
       try apply Nat.leb_le in B; try apply Nat.leb_gt in B;
       eexists; split; try reflexivity; lia.
Qed.

Lemma second_write_keeps_confirmed_limit c top w :
  exists n, highest (update_other c w top) = Some n /\ top <= n.
Proof.
  unfold update_other. destruct (keep_first c), w; simpl;
    eexists; split; try reflexivity; lia.
Qed.


(* Recovery discards unused credit. It never writes at an address for which a
   prior incarnation could have submitted I/O, even after another failed seal
   update. The two comparisons also cover cuts during takeover publication. *)
Inductive event : copies -> nat -> copies -> nat -> Prop :=
| cut_first c high before future w :
    highest c = Some before -> high <= before -> before <= future ->
    (w = None \/ exists n, w = Some n /\ n <= future) ->
    event c high (update_weak c w) high
| cut_second c high before future w :
    highest c = Some before -> high <= before -> before <= future ->
    (w = None \/ exists n, w = Some n /\ n <= future) ->
    event c high (update_other c w future) high
| admitted_write c high future offset :
    highest c = Some future -> c = (Some future, Some future) ->
    high <= offset -> offset < future ->
    event c high c (S offset).

Definition covers c high := exists top, highest c = Some top /\ high <= top.
Theorem each_cut_or_write_preserves_spent_boundary c high c' high' :
  event c high c' high' -> covers c' high'.
Proof.
  intros H; destruct H as [c high before future w H L M W|c high before future w H L M W|c high future offset H C L M]; unfold covers.
  - destruct (weak_keeps_known_limit c before w H) as (n&E&Top); exists n; split; [exact E|lia].
  - destruct (second_write_keeps_confirmed_limit c future w) as (n&E&Top); exists n; split; [exact E|lia].
  - exists future; split; [assumption|lia].
Qed.

Inductive history : copies -> nat -> copies -> nat -> Prop :=
| nil_history c high : history c high c high
| more_history c high middle hm last hl :
    history c high middle hm -> event middle hm last hl -> history c high last hl.

Theorem recovered_owner_never_reenters_spent_prefix c high c' high' top :
  covers c high -> history c high c' high' -> highest c' = Some top -> high' <= top.
Proof.
  intros C H E. assert (C' : covers c' high').
  { destruct H; [exact C|eapply each_cut_or_write_preserves_spent_boundary; eassumption]. }
  destruct C' as (n&S&L). congruence.
Qed.

(* Guard for all canonical frame writes. An inclusive endpoint would allow
   one write after the durable credit and invalidate recovery's bound. *)
Definition permitted (start limit offset : nat) := (start <=? offset) && (offset <? limit).
Theorem permission_is_a_half_open_interval start limit offset :
  permitted start limit offset = true <-> start <= offset < limit.
Proof. unfold permitted; now rewrite Bool.andb_true_iff, Nat.leb_le, Nat.ltb_lt. Qed.

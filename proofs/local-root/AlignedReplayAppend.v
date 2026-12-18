From Stdlib Require Import Arith.PeanoNat Lists.List Lia.
Import ListNotations.

(* first and limit are exclusive physical cursors at adjacent batch boundaries.
   The model assumes writes stay within the sectors the caller has reserved.
   It does not assert atomic sectors or establish a block-device failure model. *)
Definition sector_size : nat := 4096.
Definition aligned (cursor : nat) : Prop := exists n, cursor = n * sector_size.
Definition covers_sector (start limit sector : nat) : Prop :=
  start < (S sector) * sector_size /\ sector * sector_size < limit.

Theorem adjacent_appends_do_not_share_a_sector : forall start boundary limit sector,
  aligned boundary ->
  covers_sector start boundary sector ->
  covers_sector boundary limit sector -> False.
Proof.
  intros start boundary limit sector [n H] [_ L] [R _].
  subst boundary. unfold sector_size in *. lia.
Qed.

(* After verifying the observed framing, compare its old boundary against
   the still-selected predecessor as well as against the full successor.
   Abstract equality assumes the digest checks and framing codec are sound. *)
Section Split.
Variable envelope : Type.
Record frontier := {
  end_offset : nat;
  next_sequence : nat;
  frames : list envelope;
}.

Definition matches (expected : frontier) (off seq : nat) (seen : list envelope) : Prop :=
  off = end_offset expected /\ seq = next_sequence expected /\ seen = frames expected.

Definition split_replays (old new : frontier) (old_off old_seq new_off new_seq : nat)
                        (prefix suffix : list envelope) : Prop :=
  matches old old_off old_seq prefix /\
  matches new new_off new_seq (prefix ++ suffix).

Theorem split_requires_the_committed_prefix : forall old new o s o' s' seen tail,
  split_replays old new o s o' s' seen tail ->
  (o, s) = (end_offset old, next_sequence old) /\
  frames new = frames old ++ tail.
Proof. intros * [[Hoff [Hseq Hprefix]] [_ [_ Hfull]]]; subst; auto. Qed.

Theorem valid_successor_cannot_replace_the_old_prefix : forall old new o s o' s' seen tail,
  seen <> frames old ->
  ~ split_replays old new o s o' s' seen tail.
Proof. intros * Hbad [[_ [_ Hprefix]] _]; contradiction. Qed.
End Split.

Print Assumptions adjacent_appends_do_not_share_a_sector.
Print Assumptions split_requires_the_committed_prefix.
Print Assumptions valid_successor_cannot_replace_the_old_prefix.

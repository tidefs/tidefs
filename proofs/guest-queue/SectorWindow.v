(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith.NArith Lia.
From TideGuest Require Import StableWrite.
Local Open Scope bool_scope.
Local Open Scope N_scope.

(* The card exposes sectors. The named volume owner reads and publishes
   whole blocks under one exclusive pin, with no intervening writer. *)
Definition base at_byte := at_byte / 4096 * 4096.
Definition skip at_byte := at_byte mod 4096.
Definition blocks at_byte len := (skip at_byte + len + 4095) / 4096.
Definition finish at_byte len := base at_byte + blocks at_byte len * 4096.

Theorem covered_window owner q count :
  classify owner q = R.ReadData -> R.capacity q = count * 4096 ->
  let start := R.sector q * 512 in
  let len := R.input q in
  base start + skip start = start /\
  start + len <= finish start len <= R.capacity q /\
  0 < blocks start len <= 33.
Proof.
  rewrite write_exact. intros (_ & _ & _ & Hlen & _ & Hbound) Hcap.
  cbv zeta. set (x := R.sector q * 512) in *.
  unfold finish, base, blocks, skip.
  pose proof (N.div_mod x 4096 ltac:(discriminate)).
  pose proof (N.mod_upper_bound x 4096 ltac:(discriminate)).
  remember (x mod 4096 + R.input q + 4095) as n.
  pose proof (N.div_mod n 4096 ltac:(discriminate)).
  pose proof (N.mod_upper_bound n 4096 ltac:(discriminate)).
  generalize dependent (n / 4096). generalize dependent (n mod 4096).
  generalize dependent (x / 4096). generalize dependent (x mod 4096).
  intros. repeat split; lia.
Qed.

(* Read the window at base, patch it at skip, write back at base.
   Addresses outside the actual write must keep their original bytes,
   including the two partial edge blocks. *)
Definition patch (old payload : N -> N) start len addr :=
  let offset := addr - base start in
  if (base start <=? addr) && (addr <? finish start len) then
    if (skip start <=? offset) && (offset <? skip start + len)
    then payload (offset - skip start) else old (base start + offset)
  else old addr.

Theorem patch_exact old payload start len addr :
  patch old payload start len addr =
    if (start <=? addr) && (addr <? start + len)
    then payload (addr - start) else old addr.
Proof.
  unfold patch, finish, base, blocks, skip.
  pose proof (N.div_mod start 4096 ltac:(discriminate)).
  remember (start mod 4096 + len + 4095) as n.
  pose proof (N.div_mod n 4096 ltac:(discriminate)).
  pose proof (N.mod_upper_bound n 4096 ltac:(discriminate)).
  generalize dependent (n / 4096). generalize dependent (n mod 4096).
  generalize dependent (start / 4096). generalize dependent (start mod 4096).
  intros. repeat match goal with
  | |- context[?a <=? ?b] => destruct (N.leb_spec0 a b); try lia
  | |- context[?a <? ?b] => destruct (N.ltb_spec0 a b); try lia
  end; cbn [andb]; try reflexivity; f_equal; lia.
Qed.

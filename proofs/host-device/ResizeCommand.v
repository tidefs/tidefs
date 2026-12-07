(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith.
Local Open Scope N_scope.
(* Linux ublk_ctrl_set_size reads the first inline data word, not the
   parameter buffer used by SET_PARAMS. Model the privileged command. *)
Inductive source := InlineTarget | Zero.
Record wire := Cmd { length:source; address:source; data0:source }.
Definition request := Cmd Zero Zero InlineTarget.
Definition value sectors s := match s with InlineTarget=>sectors|Zero=>0 end.
Definition kernel_capacity sectors cmd := value sectors (data0 cmd).
Theorem inline_resize sectors : kernel_capacity sectors request=sectors /\
 value sectors (length request)=0 /\ value sectors (address request)=0.
Proof. repeat split;reflexivity. Qed.
Lemma buffer_only_sets_zero sectors len addr : kernel_capacity sectors (Cmd len addr Zero)=0.
Proof. reflexivity. Qed.

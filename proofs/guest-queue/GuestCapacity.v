(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith.NArith Bool.Bool Strings.String Lia.
From TideGuest Require ReadOnlyBlock.
Module R:=ReadOnlyBlock.
Local Open Scope N_scope.
(* The sector count is unsigned on the wire, but this Linux guest profile
   must also have a nonnegative, representable byte offset at end-of-disk. *)
Definition limit:=2^63-1.
Definition admit bytes:=if (0<?bytes) && (bytes mod 4096=?0) && (bytes<=?limit)
 then Some (bytes/512) else None.
Theorem exact bytes sectors : admit bytes=Some sectors <->
 0<bytes /\ bytes mod 4096=0 /\ bytes<=limit /\ sectors=bytes/512.
Proof. unfold admit;destruct (_ && _) eqn:E.
 - apply andb_true_iff in E as [E L];apply andb_true_iff in E as [P M];apply N.ltb_lt in P;apply N.eqb_eq in M;apply N.leb_le in L;intuition congruence.
 - split;[discriminate|intros [P [M [L _]]]];rewrite (proj2 (N.ltb_lt _ _) P),M,(proj2 (N.leb_le _ _) L) in E;discriminate. Qed.
Lemma endpoints bytes sectors : admit bytes=Some sectors -> sectors*512=bytes /\ 8<=sectors.
Proof. intro A;apply exact in A as [P [M [_ ->]]]. assert (E:bytes=4096*(bytes/4096)) by (now apply N.Div0.div_exact).
 assert (D:bytes/512=(bytes/4096)*8). { rewrite E at 1;replace (4096*(bytes/4096)) with ((bytes/4096)*8*512) by ring;apply N.div_mul;discriminate. } rewrite D;lia. Qed.
Theorem final_read bytes sectors : admit bytes=Some sectors ->
 R.eval (R.Q 0 (sectors-8) 0 4096 bytes false) R.policy=R.ReadData /\
 R.eval (R.Q 0 sectors 0 4096 bytes false) R.policy<>R.ReadData.
Proof. intro A;pose proof(endpoints _ _ A) as [E P];split.
 - apply R.read_exact;unfold R.readable;cbn [R.opcode R.sector R.input R.output R.capacity];repeat split;try reflexivity;lia.
 - intro H;apply R.read_exact in H;unfold R.readable in H;cbn [R.opcode R.sector R.input R.output R.capacity] in H;lia. Qed.
Definition open_writer {A:Type} bytes (take:N->A):=option_map take (admit bytes).
Lemma refused_no_takeover A bytes (take:N->A) : admit bytes=None -> open_writer bytes take=None.
Proof. unfold open_writer;now intros ->. Qed.
(* Render the same ordered gates in bounded unsigned arithmetic. *)
Inductive gate:=Positive|Whole|Offset.
Definition check g bytes:=match g with Positive=>0<?bytes|Whole=>bytes mod 4096=?0|Offset=>bytes<=?limit end.
Inductive guard:=One (g:gate)|Both (a b:guard).
Definition profile:=Both (Both (One Positive) (One Whole)) (One Offset).
Fixpoint passes bytes g:=match g with One x=>check x bytes|Both a b=>passes bytes a && passes bytes b end.
Lemma gates bytes: admit bytes=if passes bytes profile then Some(bytes/512) else None. Proof. reflexivity. Qed.
Local Open Scope string_scope.
Definition rust g:=match g with Positive=>"bytes != 0"|Whole=>"bytes % 4096 == 0"|Offset=>"bytes <= i64::MAX as u64" end.
Fixpoint condition g:=match g with One x=>rust x|Both a b=>condition a++" && "++condition b end.
Definition emit:="if "++condition profile++" { Some(bytes / 512) } else { None }".

(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Lia Strings.String.
Local Open Scope N_scope.
(* QEMU userspace addresses identify vring tables, not guest physical or
   backend host pointers. Region geometry is separately authorized. *)
Definition translate base size addr span : option N :=
 if (base <=? addr) && (0 <? span) && (span <=? size) && (addr-base <=? size-span)
 then Some (addr-base) else None.
Theorem translated_exact b s a n k : translate b s a n=Some k <->
 b+k=a /\ 0<n /\ k+n<=s.
Proof. unfold translate;destruct (_ && _) eqn:E.
 - repeat rewrite andb_true_iff in E. destruct E as [[[A B] C] D]. apply N.leb_le in A,C,D;apply N.ltb_lt in B;split;intros H;[injection H|destruct H as [H _];f_equal];lia.
 - split;[discriminate|]. intros [A [B C]]. assert (b<=a /\ n<=s /\ a-b<=s-n) as [D [F G]] by lia.
   apply N.leb_le in D,F,G;apply N.ltb_lt in B;rewrite D,F,G,B in E;discriminate. Qed.
Theorem same_byte b s a n k g f i : translate b s a n=Some k -> i<n ->
 b+(k+i)=a+i /\ g+k+i<g+s /\ f+k+i<f+s.
Proof. rewrite translated_exact;intros;lia. Qed.
Theorem outside_rejected b s a n : a<b \/ a+n>b+s -> translate b s a n=None.
Proof. intro H;destruct(translate b s a n) eqn:E;auto. apply translated_exact in E;lia. Qed.
Inductive table := Desc | Avail | Used.
Definition bytes t q := match t with Desc=>16*q|Avail=>6+2*q|Used=>6+8*q end.
Inductive role := Hiprio | Request.
Definition roles a b : option (role*role) := if (a=?0)&&(b=?1) then Some(Hiprio,Request) else if (a=?1)&&(b=?0) then Some(Request,Hiprio) else None.
Theorem roles_complete a b : roles a b<>None <-> (a=0 /\ b=1) \/ (a=1 /\ b=0).
Proof. destruct a as [|[x|x|]], b as [|[y|y|]];cbn; intuition congruence. Qed.
Inductive atom := Base | Size | Addr | Span | Zero.
Inductive expr := Term (a:atom) | Diff (a b:expr).
Inductive guard := Le (a b:expr) | Lt (a b:expr) | Both (a b:guard).
Fixpoint val b s a n e := match e with Term Base=>b|Term Size=>s|Term Addr=>a|Term Span=>n|Term Zero=>0|Diff x y=>val b s a n x-val b s a n y end.
Fixpoint valid b s a n g := match g with Le x y=>val b s a n x <=? val b s a n y|Lt x y=>val b s a n x <? val b s a n y|Both x y=>valid b s a n x && valid b s a n y end.
Definition delta := Diff (Term Addr) (Term Base).
Definition within := Both (Both (Both (Le (Term Base) (Term Addr)) (Lt (Term Zero) (Term Span))) (Le (Term Span) (Term Size))) (Le delta (Diff (Term Size) (Term Span))).
Theorem program_exact b s a n : (if valid b s a n within then Some(val b s a n delta) else None)=translate b s a n. Proof. reflexivity. Qed.
Open Scope string_scope.
(* Left-to-right short circuit makes both u64 differences defined. *)
Fixpoint op e := match e with Term Base=>"base"|Term Size=>"size"|Term Addr=>"addr"|Term Span=>"span"|Term Zero=>"0"|Diff x y=>op x++" - "++op y end.
Fixpoint code g := match g with Le x y=>op x++" <= "++op y|Lt x y=>op x++" < "++op y|Both x y=>code x++" && "++code y end.
Set Printing Width 1000.
Redirect "vhost-offset" Eval vm_compute in ("if "++code within++" { Some("++op delta++") } else { None }").
(* The same three extents used by the split-ring checker. *)
Inductive length_expr := Scale (n:N) | Pad (n:N) (x:length_expr).
Definition layout_len t := match t with Desc=>Scale 16|Avail=>Pad 6 (Scale 2)|Used=>Pad 6 (Scale 8) end.
Fixpoint length_value q x := match x with Scale n=>(n*q)%N|Pad n y=>(n+length_value q y)%N end.
Theorem lengths_exact t q : length_value q (layout_len t)=bytes t q. Proof. destruct t;reflexivity. Qed.
From Stdlib Require Import Numbers.DecimalString.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Fixpoint length_code x := match x with Scale n=>digits n++" * n"|Pad n y=>digits n++" + "++length_code y end.
Redirect "vhost-table-bytes" Eval vm_compute in ("("++length_code(layout_len Desc)++", "++length_code(layout_len Used)++", "++length_code(layout_len Avail)++")").

(* SET_VRING_ADDR has a fourth address word for dirty logging. Without the
   flag it is not an address input to this profile, even when nonzero. *)
Definition table_word t : N := match t with Desc=>8|Used=>16|Avail=>24 end.
Definition words flags := if N.eqb flags 0 then Some(table_word Desc,table_word Used,table_word Avail) else None.
Definition vring fields flags base size q := match words flags with
 | Some(d,u,a)=>match translate base size (fields d) (bytes Desc q),translate base size (fields u) (bytes Used q),translate base size (fields a) (bytes Avail q) with
   | Some x,Some y,Some z=>Some(x,y,z)|_,_,_=>None end | None=>None end.
Theorem no_log_read (fields:N->N) flags b s q n :
 vring (fun off=>if N.eqb off 32 then n else fields off) flags b s q=vring fields flags b s q.
Proof. unfold vring,words;destruct (N.eqb flags 0);reflexivity. Qed.
Theorem reject_flags fields flags b s q : flags<>0%N -> vring fields flags b s q=None.
Proof. intro H;apply N.eqb_neq in H;unfold vring,words;rewrite H;reflexivity. Qed.
Theorem checked_words fields b s q x y z : vring fields 0 b s q=Some(x,y,z) ->
 translate b s (fields 8) (bytes Desc q)=Some x /\ translate b s (fields 16) (bytes Used q)=Some y /\ translate b s (fields 24) (bytes Avail q)=Some z.
Proof.
 set (d:=translate b s (fields 8) (bytes Desc q));set (u:=translate b s (fields 16) (bytes Used q));set (a:=translate b s (fields 24) (bytes Avail q)).
 change (match d,u,a with Some i,Some j,Some k=>Some(i,j,k)|_,_,_=>None end=Some(x,y,z) -> d=Some x /\ u=Some y /\ a=Some z).
 destruct d,u,a;intuition congruence. Qed.
Definition word_tuple := "("++digits(table_word Desc)++", "++digits(table_word Used)++", "++digits(table_word Avail)++")".
Redirect "vhost-unlogged" Eval vm_compute in ("(flags == 0).then_some("++word_tuple++")").

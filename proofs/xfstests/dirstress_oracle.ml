
(** val fst : ('a1 * 'a2) -> 'a1 **)

let fst = function
| (x, _) -> x

(** val snd : ('a1 * 'a2) -> 'a2 **)

let snd = function
| (_, y) -> y

(** val length : 'a1 list -> int **)

let rec length = function
| [] -> 0
| _ :: l' -> Stdlib.Int.succ (length l')

(** val app : 'a1 list -> 'a1 list -> 'a1 list **)

let rec app l m =
  match l with
  | [] -> m
  | a :: l1 -> a :: (app l1 m)

(** val mul : int -> int -> int **)

let rec mul = ( * )

module Nat =
 struct
  (** val divmod : int -> int -> int -> int -> int * int **)

  let rec divmod x y q u =
    (fun fO fS n -> if n=0 then fO () else fS (n-1))
      (fun _ -> (q, u))
      (fun x' ->
      (fun fO fS n -> if n=0 then fO () else fS (n-1))
        (fun _ -> divmod x' y (Stdlib.Int.succ q) y)
        (fun u' -> divmod x' y q u')
        u)
      x

  (** val div : int -> int -> int **)

  let div x y =
    (fun fO fS n -> if n=0 then fO () else fS (n-1))
      (fun _ -> y)
      (fun y' -> fst (divmod x y' 0 y'))
      y
 end

(** val map : ('a1 -> 'a2) -> 'a1 list -> 'a2 list **)

let rec map f = function
| [] -> []
| a :: l0 -> (f a) :: (map f l0)

(** val in_dec : ('a1 -> 'a1 -> bool) -> 'a1 -> 'a1 list -> bool **)

let rec in_dec h a = function
| [] -> false
| a0 :: l0 -> let s = h a0 a in if s then true else in_dec h a l0

(** val count_occ : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 -> int **)

let rec count_occ eq_dec l x =
  match l with
  | [] -> 0
  | y :: tl ->
    let n = count_occ eq_dec tl x in
    if eq_dec y x then Stdlib.Int.succ n else n

(** val forallb : ('a1 -> bool) -> 'a1 list -> bool **)

let rec forallb f = function
| [] -> true
| a :: l0 -> (&&) (f a) (forallb f l0)

(** val nodup : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 list **)

let rec nodup decA = function
| [] -> []
| x :: xs -> if in_dec decA x xs then nodup decA xs else x :: (nodup decA xs)

(** val same_jobs : ('a1 -> 'a1 -> bool) -> 'a1 list -> 'a1 list -> bool **)

let same_jobs dec xs ys =
  forallb (fun a -> (=) (count_occ dec xs a) (count_occ dec ys a)) (app xs ys)

type work = { slot : int; pid : int; directory : int; creates : int;
              scrambles : int; sweeps : int }

(** val work_eq : work -> work -> bool **)

let work_eq x y =
  let { slot = slot0; pid = pid0; directory = directory0; creates = creates0;
    scrambles = scrambles0; sweeps = sweeps0 } = x
  in
  let { slot = slot1; pid = pid1; directory = directory1; creates = creates1;
    scrambles = scrambles1; sweeps = sweeps1 } = y
  in
  if (=) slot0 slot1
  then if (=) pid0 pid1
       then if (=) directory0 directory1
            then if (=) creates0 creates1
                 then if (=) scrambles0 scrambles1
                      then (=) sweeps0 sweeps1
                      else false
                 else false
            else false
       else false
  else false

(** val planned : int -> int -> int -> int list -> work list **)

let rec planned first sharing files = function
| [] -> []
| p :: rest ->
  { slot = first; pid = p; directory = (Nat.div first sharing); creates =
    files; scrambles = (mul (Stdlib.Int.succ (Stdlib.Int.succ 0)) files);
    sweeps = files } :: (planned (Stdlib.Int.succ first) sharing files rest)

(** val row : (int * int) list **)

let row =
  ((Stdlib.Int.succ 0), (Stdlib.Int.succ 0)) :: (((Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    0))))), (Stdlib.Int.succ 0)) :: (((Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ 0))))),
    (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ (Stdlib.Int.succ
    (Stdlib.Int.succ 0)))))) :: []))

type outcome =
| Exited of int
| Signaled of int

(** val success : (int * outcome) -> bool **)

let success w =
  match snd w with
  | Exited code -> (=) code 0
  | Signaled _ -> false

(** val accepts :
    int -> int -> int -> int list -> work list -> (int * outcome) list -> bool
    -> bool **)

let accepts n sharing files ids reports waits clean =
  (&&)
    ((&&)
      ((&&)
        ((&&) ((&&) ((=) (length ids) n) ((=) (length (nodup (=) ids)) n))
          (same_jobs work_eq reports (planned 0 sharing files ids)))
        (same_jobs (=) (map fst waits) ids))
      (forallb success waits))
    clean

# sixth

:)

## Pass

Syntax error
```typ ignore
#let a = ...
```

Eval error
```typ no-run
// Would fail to compile
#unknown-function()
```

Compiles
```typ
#let identity(content) = content
#identity[Hi]
```

Code
```typc
let identity(content) = content
identity[Hi]
```

Math
```typm
vec(1, 2, 3)
```

Ignored, because the code block is unclosed.
- List
  ```typc
 text("hi")

## Fail

Multiple attributes
```typ no-run ignore
```

Unknown attribute
```typ alskdfjlksadj
```

Syntax error
- Block
  ```typ
  // Mind the blank lines.


  #unclosed(
  ```

Syntax error
> ```typ no-run
>    // In block quote.
>     #let a = 9lalalalala
> ```

Eval error
```typ
		// Tab indented lines.
		#unknown-function()
```

Code
>```typc
>// Block quote without space.
>2 + false
>```

Math
  ```typm
  binom(1)
  ```

# second

Have a look at the [wikipedia article](https://en.wikipedia.org/wiki/Second) about the SI unit.

```typ no-run
#import "@local/second:0.2.1"
```

Examples from: <https://developer.mozilla.org/en-US/docs/Web/HTML/Guides/Responsive_images#how_do_you_create_responsive_images>

<img
  srcset="elva-fairy-480w.jpg 480w, elva-fairy-800w.jpg 800w"
  sizes="(width <= 600px) 480px, 800px"
  src="elva-fairy-800w.jpg"
  alt="image with width specifier" />

<img
  srcset="elva-fairy-320w.jpg, elva-fairy-240w.jpg .5x, elva-fairy-480w.jpg 1.5x, elva-fairy-640w.jpg 2x"
  src="elva-fairy-640w.jpg"
  alt="image with pixel density specifier" />
